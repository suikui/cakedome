//! The README example as a complete program on an in-memory SQLite DB.
//!
//! Run with `cargo run --example basic`.

use std::sync::Arc;

use cakedome::prelude::*;
use sea_orm::Set;
use sea_orm::entity::prelude::*;

/// The user of the request, a type of your own.
struct User {
    admin: bool,
}

/// Only admins delete, and nobody does anything without logging in.
fn allowed(ctx: &Context, action: Action) -> bool {
    ctx.extension::<User>()
        .is_some_and(|user| user.admin || action != Action::Delete)
}

struct CustomersDome;

#[async_trait]
impl Dome for CustomersDome {
    type Entity = customers::Entity;

    // Each Dome names its lifecycle and managed columns.
    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.soft_deleted_when_false(customers::Column::IsActive)
            .created_column(customers::Column::Created)
            .modified_column(customers::Column::Modified)
    }

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(allowed(ctx, action))
    }
}

struct OrdersDome;

impl OrdersDome {
    const CUSTOMER: BelongsToOf<Self, CustomersDome> =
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

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(allowed(ctx, action))
    }
}

async fn run(db: DatabaseConnection) -> Result<(), RepoError> {
    let mut registry = Registry::new();
    registry.add(CustomersDome);
    registry.add(OrdersDome);
    registry.verify();
    let registry = Arc::new(registry);

    // One Context per request: who is asking, and which connection to use.
    let ctx = Context::new(db, registry).with_extension(User { admin: false });

    let customer = ctx
        .repo::<CustomersDome>()
        .insert(customers::ActiveModel {
            name: Set("Acme".into()),
            ..Default::default()
        })
        .await?;
    let orders = ctx.repo::<OrdersDome>();
    orders
        .insert(orders::ActiveModel {
            customer_id: Set(customer.id),
            title: Set("First order".into()),
            ..Default::default()
        })
        .await?;

    let rows = orders.find().contain(OrdersDome::CUSTOMER).all().await?;
    let json = orders.to_json(&rows).await?; // [{"id": 1, "title": …, "customer": {…}}]
    println!("{}", serde_json::to_string_pretty(&json).unwrap());
    Ok(())
}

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

#[tokio::main]
async fn main() {
    // An in-memory SQLite DB is per connection, so keep a single one.
    let mut options = sea_orm::ConnectOptions::new("sqlite::memory:");
    options
        .max_connections(1)
        .min_connections(1)
        .sqlx_logging(false);
    let db = sea_orm::Database::connect(options).await.unwrap();
    let backend = db.get_database_backend();
    let schema = sea_orm::Schema::new(backend);
    for table in [
        schema.create_table_from_entity(customers::Entity),
        schema.create_table_from_entity(orders::Entity),
    ] {
        db.execute_unprepared(&backend.build(&table).sql)
            .await
            .unwrap();
    }
    run(db).await.unwrap();
}
