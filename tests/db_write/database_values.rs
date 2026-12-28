//! Values that the database chooses in an insert: a foreign key with a default, which is checked like
//! one that was given, and the key of the row, which has to be the one that was given.

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::policy::Action;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
};
use serde_json::json;

use crate::backend::runs_on;
use crate::common::{PlainDome, columns, registry};
use crate::entity_macro::entity;
use crate::support::{Log, create_table, db, in_transaction, is_usage_error_with, system_context};

entity!(boxes, "boxes", {
    #[sea_orm(primary_key)]
    pub id: i64,
});
entity!(statuses, "statuses", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    pub active: bool,
    pub secret: bool,
});
entity!(tickets, "tickets", {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub box_id: Option<i64>,
    #[sea_orm(default_value = 1)]
    pub status_id: i64,
});
entity!(labels, "labels", {
    #[sea_orm(primary_key)]
    pub id: i64,
});
entity!(box_labels, "box_labels", {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub box_id: i64,
    pub label_id: i64,
    #[sea_orm(default_value = 1)]
    pub status_id: i64,
});
entity!(tasks, "tasks", {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub title: String,
    pub owner_id: i64,
    pub payer_id: Option<i64>,
});
entity!(details, "details", {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub name: String,
});

struct Boxes;

impl Boxes {
    const TICKETS: HasManyOf<Self, Tickets> = HasManyOf::new("tickets", tickets::Column::BoxId);
    const LABELS: ManyToManyOf<Self, BoxLabels, PlainDome<labels::Entity>> = ManyToManyOf::new(
        "labels",
        box_labels::Column::BoxId,
        box_labels::Column::LabelId,
    );
}

impl Dome for Boxes {
    type Entity = boxes::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, boxes::Entity>) -> DomeConfig<'_, boxes::Entity> {
        e.association(Self::TICKETS).association(Self::LABELS)
    }
}

/// `row_access(View)` hides the secret ones.
struct Statuses;

#[async_trait]
impl Dome for Statuses {
    type Entity = statuses::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, statuses::Entity>) -> DomeConfig<'_, statuses::Entity> {
        e.soft_deleted_when_false(statuses::Column::Active)
    }

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::all().add(statuses::Column::Secret.eq(false)),
            _ => Condition::all(),
        })
    }
}

/// Logs the rows it saves. `forget` leaves the status out in `before_save`.
struct Tickets {
    saved: Log,
    forget: bool,
}

#[async_trait]
impl Dome for Tickets {
    type Entity = tickets::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, tickets::Entity>) -> DomeConfig<'_, tickets::Entity> {
        e.association(BelongsToOf::<Self, Statuses>::new(
            "status",
            tickets::Column::StatusId,
        ))
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut tickets::ActiveModel,
        _mode: WriteMode,
        _before: Option<&tickets::Model>,
    ) -> Result<(), RepoError> {
        if self.forget {
            am.status_id = NotSet;
        }
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        model: &tickets::Model,
        _mode: WriteMode,
        _before: Option<&tickets::Model>,
    ) -> Result<(), RepoError> {
        self.saved.push(format!("status {}", model.status_id));
        Ok(())
    }
}

struct BoxLabels;

impl Dome for BoxLabels {
    type Entity = box_labels::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, box_labels::Entity>) -> DomeConfig<'_, box_labels::Entity> {
        e.association(BelongsToOf::<Self, Statuses>::new(
            "status",
            box_labels::Column::StatusId,
        ))
    }
}

/// The database computes the payer from the owner. Only the payer is an association.
struct Tasks;

impl Dome for Tasks {
    type Entity = tasks::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, tasks::Entity>) -> DomeConfig<'_, tasks::Entity> {
        e.association(BelongsToOf::<Self, Statuses>::new(
            "payer",
            tasks::Column::PayerId,
        ))
    }
}

/// The state of status 1, the default of the foreign keys.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Status {
    Live,
    Deleted,
    Hidden,
    Missing,
}

/// The way a row without a status is added.
#[derive(Clone, Copy, Debug)]
enum Entrance {
    Given,
    Insert,
    Patch,
    BeforeSave,
    HasMany,
    Attach,
}

/// The code and the field of a refused input, also of one of several.
pub(crate) fn refusal(error: RepoError) -> (String, &'static str) {
    match error {
        RepoError::Validation(errors) => {
            let (field, errors) = errors.0.into_iter().next().unwrap();
            (field, errors[0].code)
        }
        RepoError::IndexedValidation { errors, .. } => {
            let error = errors.into_iter().next().unwrap();
            (error.field.unwrap(), error.error.code)
        }
        other => panic!("not a validation error: {other:?}"),
    }
}

async fn add(entrance: Entrance, status: Status) -> (Result<(), RepoError>, Vec<i64>, Vec<String>) {
    let db = db().await;
    create_table(&db, boxes::Entity).await;
    create_table(&db, statuses::Entity).await;
    create_table(&db, tickets::Entity).await;
    create_table(&db, labels::Entity).await;
    create_table(&db, box_labels::Entity).await;
    if status != Status::Missing {
        let row = statuses::ActiveModel {
            id: Set(1),
            active: Set(status != Status::Deleted),
            secret: Set(status == Status::Hidden),
        };
        statuses::Entity::insert(row).exec(&*db).await.unwrap();
    }
    let saved = Log::default();
    let mut r = registry();
    r.add(Boxes);
    r.add(Statuses);
    r.add(Tickets {
        saved: saved.clone(),
        forget: matches!(entrance, Entrance::BeforeSave),
    });
    r.add(BoxLabels);
    r.add(PlainDome::<labels::Entity>::new());
    r.verify();
    let ctx = system_context(&db, r);
    let with = |status_id| tickets::ActiveModel {
        status_id,
        ..Default::default()
    };
    let result = in_transaction(&ctx, async |tx| {
        let boxes = tx.repo::<Boxes>();
        let tickets = tx.repo::<Tickets>();
        let parent = boxes.insert(boxes::ActiveModel { id: NotSet }).await?.id;
        match entrance {
            Entrance::Given | Entrance::BeforeSave => tickets.insert(with(Set(1))).await.map(drop),
            Entrance::Insert => tickets.insert(with(NotSet)).await.map(drop),
            Entrance::Patch => {
                let am = tickets.patch(None, &columns(json!({}))).await?;
                tickets.insert(am).await.map(drop)
            }
            Entrance::HasMany => {
                let children = boxes.has_many(Boxes::TICKETS, parent);
                children.insert(with(NotSet)).await.map(drop)
            }
            Entrance::Attach => {
                let labels = tx.repo::<PlainDome<labels::Entity>>();
                let label = labels.insert(labels::ActiveModel { id: NotSet }).await?;
                let links = boxes.belongs_to_many(Boxes::LABELS, parent);
                links.attach(vec![label.id]).await.map(drop)
            }
        }
    })
    .await;
    (result, status_ids(&db).await, saved.take())
}

/// The statuses of the rows of both tables.
async fn status_ids(db: &DatabaseConnection) -> Vec<i64> {
    let tickets = tickets::Entity::find().all(db).await.unwrap();
    let links = box_labels::Entity::find().all(db).await.unwrap();
    let tickets = tickets.into_iter().map(|row| row.status_id);
    tickets
        .chain(links.into_iter().map(|row| row.status_id))
        .collect()
}

#[tokio::test]
async fn a_foreign_key_that_the_database_fills_in_is_checked() {
    let entrances = [
        Entrance::Given,
        Entrance::Insert,
        Entrance::Patch,
        Entrance::BeforeSave,
        Entrance::HasMany,
        Entrance::Attach,
    ];
    let mut wrong = Vec::new();
    for entrance in entrances {
        for status in [
            Status::Live,
            Status::Deleted,
            Status::Hidden,
            Status::Missing,
        ] {
            let (result, rows, saved) = add(entrance, status).await;
            let is_right = if status == Status::Live {
                result.is_ok() && rows == [1]
            } else {
                let refused = result.as_ref().is_err() && rows.is_empty() && saved.is_empty();
                refused
                    && refusal(result.err().unwrap()) == ("status_id".to_string(), "invalid_ref")
            };
            if !is_right {
                wrong.push(format!(
                    "{entrance:?} {status:?}: rows {rows:?}, hooks {saved:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[tokio::test]
async fn a_foreign_key_that_the_database_computes_is_checked() {
    let db = db().await;
    create_table(&db, statuses::Entity).await;
    for (id, secret) in [(1, false), (2, true), (3, false)] {
        let row = statuses::ActiveModel {
            id: Set(id),
            active: Set(true),
            secret: Set(secret),
        };
        statuses::Entity::insert(row).exec(&*db).await.unwrap();
    }
    let key = match db.get_database_backend() {
        DbBackend::Postgres => "BIGSERIAL PRIMARY KEY",
        DbBackend::MySql => "BIGINT AUTO_INCREMENT PRIMARY KEY",
        _ => "INTEGER PRIMARY KEY AUTOINCREMENT",
    };
    db.execute_unprepared(&format!(
        "CREATE TABLE tasks (id {key}, title VARCHAR(20) NOT NULL, owner_id BIGINT NOT NULL, \
         payer_id BIGINT GENERATED ALWAYS AS (owner_id) STORED)"
    ))
    .await
    .unwrap();
    let mut r = registry();
    r.add(Statuses);
    r.add(Tasks);
    r.verify();
    let ctx = system_context(&db, r);
    let repo = ctx.repo::<Tasks>();
    let owned_by = |owner| tasks::ActiveModel {
        title: Set("task".to_string()),
        owner_id: Set(owner),
        ..Default::default()
    };
    let invalid = ("payer_id".to_string(), "invalid_ref");

    let refused = in_transaction(&ctx, async |tx| {
        tx.repo::<Tasks>().insert(owned_by(2)).await
    })
    .await;
    assert_eq!(refusal(refused.unwrap_err()), invalid);
    let task = repo.insert(owned_by(1)).await.unwrap();
    let refused = in_transaction(&ctx, async |tx| {
        tx.repo::<Tasks>().update(task.id, owned_by(2)).await
    })
    .await;
    let rows = tasks::Entity::find().all(&*db).await.unwrap();
    assert_eq!(rows, std::slice::from_ref(&task), "{refused:?}");
    assert_eq!(refusal(refused.unwrap_err()), invalid);

    let updated = repo.update(task.id, owned_by(3)).await.unwrap();
    assert_eq!(updated.payer_id, Some(3));
    // As it is with a foreign key that was given, one that stays is not checked again.
    statuses::Entity::update_many()
        .col_expr(statuses::Column::Secret, true.into())
        .exec(&*db)
        .await
        .unwrap();
    let renamed = tasks::ActiveModel {
        title: Set("renamed".to_string()),
        ..Default::default()
    };
    assert_eq!(
        repo.update(task.id, renamed).await.unwrap().title,
        "renamed"
    );

    // The check comes after the write, so without a transaction the row stays.
    let refused = repo.insert(owned_by(2)).await;
    assert_eq!(refusal(refused.unwrap_err()), invalid);
    let rows = tasks::Entity::find().all(&*db).await.unwrap();
    let mut payers: Vec<Option<i64>> = rows.iter().map(|row| row.payer_id).collect();
    payers.sort();
    assert_eq!(payers, [Some(2), Some(3)]);
}

/// The parent of a detail, which has the key of its parent.
type Parents = PlainDome<statuses::Entity>;
type Details = PlainDome<details::Entity>;

const DETAIL: HasOneOf<Parents, Details> = HasOneOf::new("detail", details::Column::Id);
const PARENT: BelongsToOf<Details, Parents> = BelongsToOf::new("parent", details::Column::Id);

/// A context with the parents `ids`.
async fn parents(db: &DatabaseConnection, ids: &[i64]) -> Context {
    create_table(db, statuses::Entity).await;
    for &id in ids {
        let row = statuses::ActiveModel {
            id: Set(id),
            active: Set(true),
            secret: Set(false),
        };
        statuses::Entity::insert(row).exec(db).await.unwrap();
    }
    let mut r = registry();
    r.add(Parents::new()).association(DETAIL);
    r.add(Details::new()).association(PARENT);
    r.verify();
    system_context(db, r)
}

fn detail(id: sea_orm::ActiveValue<i64>) -> details::ActiveModel {
    details::ActiveModel {
        id,
        name: Set("detail".to_string()),
    }
}

async fn detail_ids(db: &DatabaseConnection) -> Vec<i64> {
    let rows = details::Entity::find().all(db).await.unwrap();
    rows.into_iter().map(|row| row.id).collect()
}

/// A key of AUTO_INCREMENT that the caller or the parent gives is the key of the saved row, or the
/// insert fails: MySQL takes 0 as "the next one", and SeaORM reads no negative one back without
/// RETURNING.
#[tokio::test]
async fn a_given_key_is_the_key_of_the_row_or_an_error() {
    let mut wrong = Vec::new();
    for key in [7, 0, -1] {
        for through_parent in [false, true] {
            let db = db().await;
            // MySQL would give the first row the key 1.
            let ctx = parents(&db, &[key, 1]).await;
            create_table(&db, details::Entity).await;
            let result = in_transaction(&ctx, async |tx| {
                if through_parent {
                    let parents = tx.repo::<Parents>();
                    parents.has_one(DETAIL, key).insert(detail(NotSet)).await
                } else {
                    tx.repo::<Details>().insert(detail(Set(key))).await
                }
            })
            .await;
            let rows = detail_ids(&db).await;
            let works = match key {
                7 => true,
                0 => !runs_on(&[DbBackend::MySql]),
                _ => runs_on(&[DbBackend::Postgres]),
            };
            let is_right = if works {
                result.as_ref().is_ok_and(|row| row.id == key) && rows == [key]
            } else {
                is_usage_error_with(&result, "auto_increment = false") && rows.is_empty()
            };
            if !is_right {
                wrong.push(format!(
                    "{key}, through the parent {through_parent}: {result:?}, rows {rows:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// The generated key is also a foreign key, so it is checked like any other.
#[tokio::test]
async fn a_generated_key_that_is_a_foreign_key_is_checked() {
    for (ids, is_saved) in [(&[1][..], true), (&[2][..], false)] {
        let db = db().await;
        let ctx = parents(&db, ids).await;
        create_table(&db, details::Entity).await;
        let result = in_transaction(&ctx, async |tx| {
            tx.repo::<Details>().insert(detail(NotSet)).await
        })
        .await;
        if is_saved {
            assert_eq!(result.unwrap().id, 1);
            assert_eq!(detail_ids(&db).await, [1]);
        } else {
            assert_eq!(
                refusal(result.unwrap_err()),
                ("id".to_string(), "invalid_ref")
            );
            assert_eq!(detail_ids(&db).await, Vec::<i64>::new());
        }
    }
}

/// Takes back the key that the parent gives, so that the database generates one.
struct OwnKeyDetails;

#[async_trait]
impl Dome for OwnKeyDetails {
    type Entity = details::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut details::ActiveModel,
        _mode: WriteMode,
        _before: Option<&details::Model>,
    ) -> Result<(), RepoError> {
        am.id = NotSet;
        Ok(())
    }
}

/// The child then has the parent whose key is the generated one, 1. It is checked only with a
/// belongsTo.
#[tokio::test]
async fn a_generated_key_can_give_a_child_to_another_parent() {
    const OWN: HasOneOf<Statuses, OwnKeyDetails> = HasOneOf::new("detail", details::Column::Id);
    let mut wrong = Vec::new();
    for status in [
        Status::Live,
        Status::Deleted,
        Status::Hidden,
        Status::Missing,
    ] {
        for declared in [false, true] {
            let db = db().await;
            create_table(&db, statuses::Entity).await;
            create_table(&db, details::Entity).await;
            for id in [1, 7] {
                if id == 1 && status == Status::Missing {
                    continue;
                }
                let row = statuses::ActiveModel {
                    id: Set(id),
                    active: Set(id == 7 || status != Status::Deleted),
                    secret: Set(id == 1 && status == Status::Hidden),
                };
                statuses::Entity::insert(row).exec(&*db).await.unwrap();
            }
            let mut r = registry();
            r.add(Statuses).association(OWN);
            let details = r.add(OwnKeyDetails);
            if declared {
                details.association(BelongsToOf::<OwnKeyDetails, Statuses>::new(
                    "parent",
                    details::Column::Id,
                ));
            }
            r.verify();
            let ctx = system_context(&db, r);

            let result = in_transaction(&ctx, async |tx| {
                let statuses = tx.repo::<Statuses>();
                statuses.has_one(OWN, 7).insert(detail(NotSet)).await
            })
            .await;

            let rows = detail_ids(&db).await;
            let is_right = if declared && status != Status::Live {
                rows.is_empty()
                    && result.is_err_and(|e| refusal(e) == ("id".to_string(), "invalid_ref"))
            } else {
                rows == [1] && result.is_ok_and(|row| row.id == 1)
            };
            if !is_right {
                wrong.push(format!("{status:?}, declared {declared}: rows {rows:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// SQLite gives a `BIGINT PRIMARY KEY` a rowid of its own, by which SeaORM would read another row.
#[tokio::test]
async fn a_row_read_back_by_another_key_is_an_error() {
    if !runs_on(&[DbBackend::Sqlite]) {
        return;
    }
    let db = db().await;
    let ctx = parents(&db, &[2, 42]).await;
    db.execute_unprepared("CREATE TABLE details (id BIGINT PRIMARY KEY, name TEXT NOT NULL)")
        .await
        .unwrap();
    // The next rowid is 2.
    db.execute_unprepared("INSERT INTO details (id, name) VALUES (2, 'other')")
        .await
        .unwrap();
    let result = in_transaction(&ctx, async |tx| {
        tx.repo::<Details>().insert(detail(Set(42))).await
    })
    .await;
    assert!(
        is_usage_error_with(&result, "auto_increment = false"),
        "{result:?}"
    );
    assert_eq!(detail_ids(&db).await, [2]);
}
