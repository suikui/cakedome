//! The key of the join table is the pair itself.

// The other kind of key has the same checks.
#[allow(clippy::duplicate_mod)]
#[path = "checks.rs"]
mod checks;

use cakedome::repo::RepoError;

use crate::support::in_transaction;
use checks::{Limits, PROJECT, SUZUKI, TANAKA, first_rows, give, member, rows_of, setup};

pub mod members {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "jv_members")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub project_id: i64,
        #[sea_orm(primary_key, auto_increment = false)]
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

#[tokio::test]
async fn a_pair_that_a_hook_moves_away_has_another_key() {
    let (db, ctx, _) = setup(Limits::default()).await;
    for role in ["mover", "swapper"] {
        for sync in [false, true] {
            let given = vec![(SUZUKI, member(role)), (TANAKA, member("leader"))];
            let res = in_transaction(&ctx, async |tx| give(tx, sync, given).await).await;
            assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
            assert_eq!(rows_of(&db, PROJECT).await, first_rows());
        }
    }
}
