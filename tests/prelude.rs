//! `use cakedome::prelude::*;` is enough to write and register Domes and to use their Repos;
//! globbing it together with sea-orm's prelude causes no name clashes.

mod common;

use std::sync::Arc;

use cakedome::prelude::*;
use sea_orm::entity::prelude::*;
use sea_orm::{ConnectOptions, Database, Schema, Set};
use serde_json::json;

use crate::common::columns;

mod customers {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "customers")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub is_active: bool,
        pub created: DateTimeUtc,
        pub modified: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod orders {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "orders")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub customer_id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub title: String,
        pub is_active: bool,
        pub created: DateTimeUtc,
        pub modified: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

struct User;

struct Plain<E>(std::marker::PhantomData<fn() -> E>);

#[async_trait]
impl<E: DomeEntity> Dome for Plain<E> {
    type Entity = E;

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.extension::<User>().is_some())
    }
}

type Customers = Plain<customers::Entity>;

struct OrdersDome;

impl OrdersDome {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
}

#[async_trait]
impl Dome for OrdersDome {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.soft_deleted_when_false(orders::Column::IsActive)
            .created_column(orders::Column::Created)
            .modified_column(orders::Column::Modified)
            .association(Self::CUSTOMER)
    }

    async fn validate(
        &self,
        input: &ValidationInput<'_, orders::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        if input.before.is_some_and(|b| b.title == "locked") {
            errors.add("title", "locked", "locked");
        }
        Ok(())
    }

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(action != Action::Delete && ctx.extension::<User>().is_some())
    }

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all())
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut orders::ActiveModel,
        mode: WriteMode,
        before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Edit && before.is_some_and(|b| b.title == "frozen") {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        Ok(ColumnAccess::all())
    }
}

async fn count_all<D: Dome>(ctx: &Context) -> Result<u64, RepoError> {
    ctx.repo::<D>().find().count().await
}

#[tokio::test]
async fn prelude_is_enough_to_write_register_and_use_domes() {
    let mut options = ConnectOptions::new("sqlite::memory:");
    options
        .max_connections(1)
        .min_connections(1)
        .sqlx_logging(false);
    let db: DatabaseConnection = Database::connect(options).await.unwrap();
    let schema = Schema::new(db.get_database_backend());
    let backend = db.get_database_backend();
    db.execute_unprepared(
        &backend
            .build(&schema.create_table_from_entity(customers::Entity))
            .sql,
    )
    .await
    .unwrap();
    db.execute_unprepared(
        &backend
            .build(&schema.create_table_from_entity(orders::Entity))
            .sql,
    )
    .await
    .unwrap();
    let mut registry = Registry::new();
    registry
        .add(Plain(std::marker::PhantomData::<fn() -> customers::Entity>))
        .soft_deleted_when_false(customers::Column::IsActive)
        .created_column(customers::Column::Created)
        .modified_column(customers::Column::Modified);
    registry.add(OrdersDome);
    registry.verify();
    let _: Lifecycle = registry.meta_of::<orders::Entity>().unwrap().lifecycle;
    let ctx = Context::new(db, Arc::new(registry)).with_extension(User);

    let tx: Transaction = ctx.begin().await.unwrap();
    let customer = tx
        .repo::<Customers>()
        .insert(customers::ActiveModel {
            name: Set("c".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let orders: Repo<'_, OrdersDome> = ctx.repo::<OrdersDome>();
    let am = orders
        .patch(
            None,
            &columns(json!({"customer_id": customer.id, "title": "o"})),
        )
        .await
        .unwrap();
    let order = orders.insert(am).await.unwrap();
    let key: Key<OrdersDome> = order.id;
    let found: Find<'_, OrdersDome> = orders.find();
    let detail: Loaded<orders::Model> = Loaded::from(orders.get(key).await.unwrap());
    let json = orders.to_json_one(&detail).await.unwrap();

    assert_eq!(found.count().await.unwrap(), 1);
    assert_eq!(count_all::<Customers>(&ctx).await.unwrap(), 1);
    assert_eq!(json["title"], "o");
    assert_eq!(RowId::from(key), RowId::from(order.id));
    assert!(!orders.can(Action::Delete).await.unwrap());
}

#[test]
fn prelude_names_the_other_declarations() {
    const ORDERS: HasManyOf<Customers, OrdersDome> =
        HasManyOf::new("orders", orders::Column::CustomerId)
            .sort(&[(orders::Column::Id, SortOrder::Desc)]);
    let _ = HasOneOf::<Customers, OrdersDome>::new("order", orders::Column::CustomerId);
    let _ = std::any::type_name::<ManyToManyOf<Customers, OrdersDome, Customers>>();

    assert_eq!(ORDERS.name(), "orders");
}
