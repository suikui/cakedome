//! The association operations while a `before_find` gives the row to another parent or target, when the
//! operation reads it again to write it. The row is then no longer one of the association: it is not
//! written, and the move is undone too.

use std::marker::PhantomData;

use cakedome::Context;
use cakedome::association::{HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeEntity};
use cakedome::policy::Action;
use cakedome::repo::{FindOptions, FindQuery, RepoError};
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ConnectionTrait, DatabaseConnection, EntityTrait, IntoActiveModel};

use super::error;
use crate::common::{PlainDome, registry};
use crate::entity_macro::entity;
use crate::support::{create_table, db, in_transaction, system_context};

entity!(people, "people", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
});
entity!(notes, "people_notes", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    pub person_id: Option<i64>,
    pub text: String,
});
entity!(ties, "people_ties", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    pub left_id: i64,
    pub right_id: i64,
    pub text: String,
});

type People = PlainDome<people::Entity>;
type Notes = Moving<notes::Entity>;
type Ties = Moving<ties::Entity>;

const NOTES: HasManyOf<People, Notes> = HasManyOf::new("notes", notes::Column::PersonId);
const ONLY_NOTE: HasOneOf<People, Notes> = HasOneOf::new("only_note", notes::Column::PersonId);
const TIES: ManyToManyOf<People, Ties, People> =
    ManyToManyOf::new("ties", ties::Column::LeftId, ties::Column::RightId);

/// The parent and the target of the row, and the one who gets it.
const PARENT: i64 = 1;
const TARGET: i64 = 2;
const OTHER: i64 = 3;
/// The note and the tie.
const ROW: i64 = 1;

/// Runs the statement before a row is read to be written.
struct Moving<E> {
    statement: String,
    _entity: PhantomData<fn() -> E>,
}

impl<E> Moving<E> {
    fn new(statement: &str) -> Self {
        Self {
            statement: statement.to_string(),
            _entity: PhantomData,
        }
    }
}

#[async_trait]
impl<E: DomeEntity> Dome for Moving<E> {
    type Entity = E;

    crate::common::can_by_user!();

    async fn before_find(
        &self,
        ctx: &Context,
        query: &mut FindQuery<E>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        if matches!(query.action(), Action::Edit | Action::Delete) {
            ctx.conn().execute_unprepared(&self.statement).await?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Move {
    /// The row gets the parent that it has.
    Nowhere,
    ToOtherParent,
    ToOtherTarget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    UpdateOne,
    DeleteOne,
    NullifyOne,
    Update,
    Delete,
    Nullify,
    DeleteAll,
    AttachWith,
    SyncWith,
    UpdateJoin,
    Detach,
    DetachAll,
}

use Op::*;

impl Op {
    fn is_of_ties(self) -> bool {
        matches!(
            self,
            AttachWith | SyncWith | UpdateJoin | Detach | DetachAll
        )
    }

    /// Whether it writes rows one by one that it has listed first.
    fn is_of_a_list(self) -> bool {
        matches!(self, DeleteAll | AttachWith | SyncWith | Detach | DetachAll)
    }

    fn statement(self, to: Move) -> String {
        let (table, column, person) = match (to, self.is_of_ties()) {
            (Move::Nowhere, false) => ("people_notes", "person_id", PARENT),
            (Move::Nowhere, true) => ("people_ties", "left_id", PARENT),
            (Move::ToOtherParent, false) => ("people_notes", "person_id", OTHER),
            (Move::ToOtherParent, true) => ("people_ties", "left_id", OTHER),
            (Move::ToOtherTarget, _) => ("people_ties", "right_id", OTHER),
        };
        format!("UPDATE {table} SET {column} = {person} WHERE id = {ROW}")
    }

    async fn call(self, ctx: &Context) -> Result<(), RepoError> {
        let people = ctx.repo::<People>();
        let one = people.has_one(ONLY_NOTE, PARENT);
        let many = people.has_many(NOTES, PARENT);
        let pairs = people.belongs_to_many(TIES, PARENT);
        let note = notes::ActiveModel {
            text: Set("changed".to_string()),
            ..Default::default()
        };
        let tie = ties::ActiveModel {
            text: Set("changed".to_string()),
            ..Default::default()
        };
        match self {
            UpdateOne => one.update(note).await.map(drop),
            DeleteOne => one.delete().await,
            NullifyOne => one.nullify().await,
            Update => many.update(ROW, note).await.map(drop),
            Delete => many.delete(ROW).await,
            Nullify => many.nullify(ROW).await,
            DeleteAll => many.delete_all().await,
            AttachWith => pairs.attach_with(vec![(TARGET, tie)]).await,
            SyncWith => pairs.sync_with(vec![(TARGET, tie)]).await,
            UpdateJoin => pairs.update_join(TARGET, tie).await.map(drop),
            Detach => pairs.detach(vec![TARGET]).await,
            DetachAll => pairs.detach_all().await,
        }
    }

    /// The rows after it has written the row of the parent.
    fn written(self) -> Rows {
        let (mut notes, mut ties) = seeded();
        match self {
            UpdateOne | Update => notes[0].text = "changed".to_string(),
            NullifyOne | Nullify => notes[0].person_id = None,
            DeleteOne | Delete | DeleteAll => notes.clear(),
            AttachWith | SyncWith | UpdateJoin => ties[0].text = "changed".to_string(),
            Detach | DetachAll => ties.clear(),
        }
        (notes, ties)
    }
}

type Rows = (Vec<notes::Model>, Vec<ties::Model>);

fn seeded() -> Rows {
    let note = notes::Model {
        id: ROW,
        person_id: Some(PARENT),
        text: "text".to_string(),
    };
    let tie = ties::Model {
        id: ROW,
        left_id: PARENT,
        right_id: TARGET,
        text: "text".to_string(),
    };
    (vec![note], vec![tie])
}

async fn seed(db: &DatabaseConnection) {
    notes::Entity::delete_many().exec(db).await.unwrap();
    ties::Entity::delete_many().exec(db).await.unwrap();
    let (notes, ties) = seeded();
    let notes = notes.into_iter().map(IntoActiveModel::into_active_model);
    let ties = ties.into_iter().map(IntoActiveModel::into_active_model);
    notes::Entity::insert_many(notes).exec(db).await.unwrap();
    ties::Entity::insert_many(ties).exec(db).await.unwrap();
}

async fn rows(db: &DatabaseConnection) -> Rows {
    let notes = notes::Entity::find().all(db).await.unwrap();
    let ties = ties::Entity::find().all(db).await.unwrap();
    (notes, ties)
}

#[tokio::test]
async fn a_row_that_has_left_the_association_is_not_written() {
    let db = db().await;
    create_table(&db, people::Entity).await;
    create_table(&db, notes::Entity).await;
    create_table(&db, ties::Entity).await;
    let people = [PARENT, TARGET, OTHER].map(|id| people::ActiveModel { id: Set(id) });
    people::Entity::insert_many(people)
        .exec(&*db)
        .await
        .unwrap();

    let mut wrong = Vec::new();
    for op in [
        UpdateOne, DeleteOne, NullifyOne, Update, Delete, Nullify, DeleteAll, AttachWith, SyncWith,
        UpdateJoin, Detach, DetachAll,
    ] {
        for to in [Move::Nowhere, Move::ToOtherParent, Move::ToOtherTarget] {
            if to == Move::ToOtherTarget && !op.is_of_ties() {
                continue;
            }
            seed(&db).await;
            let statement = op.statement(to);
            let mut r = registry();
            r.add(People::new())
                .association(NOTES)
                .association(ONLY_NOTE)
                .association(TIES);
            r.add(Notes::new(&statement));
            r.add(Ties::new(&statement));
            r.verify();

            let ctx = system_context(&db, r);
            let result = in_transaction(&ctx, async |tx| op.call(tx).await).await;
            let result = result.map_err(error);

            // It deletes the rows of the parent, whatever their targets are.
            let any_target = op == DetachAll && to == Move::ToOtherTarget;
            let expected = if to == Move::Nowhere || any_target {
                (Ok(()), op.written())
            } else if op.is_of_a_list() {
                (Err("usage".to_string()), seeded())
            } else {
                (Err("not found".to_string()), seeded())
            };
            let actual = (result, rows(&db).await);
            if actual != expected {
                wrong.push(format!("{op:?} {to:?}: {actual:?}, not {expected:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}
