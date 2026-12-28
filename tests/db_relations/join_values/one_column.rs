//! The join table has a key of its own, which the database gives to a new row.

use cakedome::repo::RepoError;
use sea_orm::ActiveValue::Set;

use crate::support::{in_transaction, is_usage_error_with};

// The other kind of key has the same checks.
#[allow(clippy::duplicate_mod)]
#[path = "checks.rs"]
mod checks;

use checks::{
    Limits, PROJECT, SATO, SUZUKI, TANAKA, first_rows, give, insert_member, member, rows_of, setup,
};

pub mod members {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "jv_members")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub project_id: i64,
        pub user_id: i64,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub role: String,
        #[sea_orm(column_type = "String(StringLen::N(50))", nullable)]
        pub note: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

fn with_id(id: i64) -> members::ActiveModel {
    members::ActiveModel {
        id: Set(id),
        ..member("leader")
    }
}

#[tokio::test]
async fn a_key_given_for_a_pair_that_exists_can_only_be_its_own() {
    let (db, ctx, _) = setup(Limits::default()).await;
    let own = checks::raw_member(&db, SATO).await.id;
    let id_only = members::ActiveModel {
        id: Set(own + 500),
        ..Default::default()
    };
    for wrong in [with_id(own + 500), id_only] {
        for sync in [false, true] {
            let tx = ctx.begin().await.unwrap();
            let refused = give(&tx, sync, vec![(SATO, wrong.clone())]).await;
            assert!(
                matches!(&refused, Err(RepoError::ManagedColumn(column)) if column == "id"),
                "{refused:?}"
            );
            tx.commit().await.unwrap();
            assert_eq!(rows_of(&db, PROJECT).await, first_rows());
        }
    }

    let given = vec![(SATO, with_id(own)), (SUZUKI, with_id(own + 500))];
    give(&ctx, false, given).await.unwrap();
    let sato = checks::raw_member(&db, SATO).await;
    assert_eq!((sato.id, sato.role.as_str()), (own, "leader"));
    assert_eq!(checks::raw_member(&db, SUZUKI).await.id, own + 500);
}

#[tokio::test]
async fn the_own_key_of_a_pair_is_no_change_and_needs_no_permission() {
    let add_only = Limits {
        add_only: true,
        ..Default::default()
    };
    let (db, ctx, log) = setup(add_only).await;
    let own = checks::raw_member(&db, SATO).await.id;
    let own_key = members::ActiveModel {
        id: Set(own),
        ..Default::default()
    };
    for sync in [false, true] {
        let tanaka = (TANAKA, members::ActiveModel::default());
        let given = vec![(SATO, own_key.clone()), tanaka];
        give(&ctx, sync, given).await.unwrap();
    }
    assert!(log.take().is_empty());
    assert_eq!(rows_of(&db, PROJECT).await, first_rows());
}

#[tokio::test]
async fn a_new_pair_with_a_taken_key_never_updates_that_row() {
    let (db, ctx, _) = setup(Limits::default()).await;
    let own = checks::raw_member(&db, SATO).await.id;
    for sync in [false, true] {
        let kept = [SATO, TANAKA].map(|user| (user, members::ActiveModel::default()));
        let mut given = Vec::from(kept);
        given.push((SUZUKI, with_id(own)));

        let refused = give(&ctx, sync, given).await;

        assert!(matches!(refused, Err(RepoError::Duplicate)), "{refused:?}");
        assert_eq!(rows_of(&db, PROJECT).await, first_rows());
        assert_eq!(checks::raw_member(&db, SATO).await.id, own);
    }
}

#[tokio::test]
async fn of_two_rows_of_one_pair_the_first_is_changed() {
    let (db, ctx, _) = setup(Limits::default()).await;
    insert_member(&db, PROJECT, SATO, "staff", None).await;

    let given = vec![(SATO, member("leader"))];
    give(&ctx, false, given).await.unwrap();

    let rows = rows_of(&db, PROJECT).await;
    let roles: Vec<_> = rows
        .iter()
        .filter(|(user, ..)| *user == SATO)
        .map(|(_, role, _)| role.as_str())
        .collect();
    assert_eq!(roles, ["leader", "staff"]);
}

#[tokio::test]
async fn a_pair_that_a_hook_moves_away_is_not_changed() {
    let (db, ctx, log) = setup(Limits::default()).await;
    for role in ["mover", "swapper"] {
        for sync in [false, true] {
            let given = vec![(SUZUKI, member(role)), (TANAKA, member("leader"))];
            let res = in_transaction(&ctx, async |tx| give(tx, sync, given).await).await;
            assert!(is_usage_error_with(&res, "left the association"), "{res:?}");
            assert_eq!(log.take().last().unwrap(), "add 12", "no hook of the pair");
            assert_eq!(rows_of(&db, PROJECT).await, first_rows());
        }
    }
}
