//! `Dome::default_contain` chooses, per request, the associations a detail read contains; the
//! schema lists every usable belongsTo whatever it chooses. A default path has no depth limit and
//! is checked against the registered associations when it is resolved.

use crate::common::Conventions;
use crate::common::PlainDome;

use cakedome::Context;
use cakedome::association::{BelongsToOf, FinderFuture, LoadQuery};
use cakedome::dome::{Dome, DomeConfig};
use sea_orm::ActiveValue::Set;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection};

use crate::common::registry;
use crate::entities::customers;
use crate::schema_view::{foreign_keys, relation_names};
use crate::support::{context, create_table, db, insert_customer, is_usage_error, user};

const ALL: &[&str] = &["entity.*"];

// ---- a path of four levels ----

/// Declares a table `$table` with the column `$fk` to the next one.
macro_rules! chain_table {
    ($module:ident, $table:literal, $fk:ident) => {
        mod $module {
            use sea_orm::entity::prelude::*;
            use serde::{Deserialize, Serialize};

            #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
            #[sea_orm(table_name = $table)]
            pub struct Model {
                #[sea_orm(primary_key)]
                pub id: i64,
                pub $fk: i64,
            }

            #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
            pub enum Relation {}

            impl ActiveModelBehavior for ActiveModel {}
        }
    };
}

chain_table!(chain_a, "chain_a", b_id);
chain_table!(chain_b, "chain_b", c_id);
chain_table!(chain_c, "chain_c", d_id);
chain_table!(chain_d, "chain_d", e_id);

mod chain_e {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "chain_e")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// Returns the default paths it is given.
struct ChainA(&'static [&'static str]);
struct ChainB;
struct ChainC;
struct ChainD;
type ChainE = PlainDome<chain_e::Entity>;

impl ChainA {
    const B: BelongsToOf<Self, ChainB> = BelongsToOf::new("b", chain_a::Column::BId);
}
impl ChainB {
    const C: BelongsToOf<Self, ChainC> = BelongsToOf::new("c", chain_b::Column::CId);
}
impl ChainC {
    const D: BelongsToOf<Self, ChainD> = BelongsToOf::new("d", chain_c::Column::DId);
}
impl ChainD {
    const E: BelongsToOf<Self, ChainE> = BelongsToOf::new("e", chain_d::Column::EId);
}

impl Dome for ChainA {
    type Entity = chain_a::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, chain_a::Entity>) -> DomeConfig<'_, chain_a::Entity> {
        t.association(Self::B)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        self.0.to_vec()
    }
}

impl Dome for ChainB {
    type Entity = chain_b::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, chain_b::Entity>) -> DomeConfig<'_, chain_b::Entity> {
        t.association(Self::C)
    }
}

impl Dome for ChainC {
    type Entity = chain_c::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, chain_c::Entity>) -> DomeConfig<'_, chain_c::Entity> {
        t.association(Self::D)
    }
}

impl Dome for ChainD {
    type Entity = chain_d::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, chain_d::Entity>) -> DomeConfig<'_, chain_d::Entity> {
        t.association(Self::E)
    }
}

/// One row in each table, linked from `chain_a` to `chain_e`; returns the id of the first.
async fn insert_chain(db: &DatabaseConnection) -> i64 {
    create_table(db, chain_a::Entity).await;
    create_table(db, chain_b::Entity).await;
    create_table(db, chain_c::Entity).await;
    create_table(db, chain_d::Entity).await;
    create_table(db, chain_e::Entity).await;
    let e = chain_e::ActiveModel {
        name: Set("末端".to_string()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    let d = chain_d::ActiveModel {
        e_id: Set(e.id),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    let c = chain_c::ActiveModel {
        d_id: Set(d.id),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    let b = chain_b::ActiveModel {
        c_id: Set(c.id),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    chain_a::ActiveModel {
        b_id: Set(b.id),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
    .id
}

fn chain_context(
    db: &DatabaseConnection,
    patterns: &[&str],
    paths: &'static [&'static str],
) -> Context {
    let mut r = registry();
    r.add(ChainA(paths));
    r.add(ChainB);
    r.add(ChainC);
    r.add(ChainD);
    r.add(ChainE::new());
    r.verify();
    context(db, user(patterns), r)
}

#[tokio::test]
async fn a_default_path_of_four_levels_is_read_to_the_end() {
    let db = db().await;
    let a = insert_chain(&db).await;
    let paths: [&[&str]; 3] = [
        &["b.c.d.e"],
        // A shorter path adds nothing to a longer one, whichever comes first.
        &["b.c.d.e", "b.c"],
        &["b", "b.c.d.e"],
    ];
    for paths in paths {
        let ctx = chain_context(&db, ALL, paths);

        let row = ctx.repo::<ChainA>().get_detail(a).await.unwrap();

        let b = row.related(ChainA::B).unwrap().unwrap();
        let c = b.related(ChainB::C).unwrap().unwrap();
        let d = c.related(ChainC::D).unwrap().unwrap();
        let e = d.related(ChainD::E).unwrap().unwrap();
        assert_eq!(e.name, "末端", "{paths:?}");
    }
}

#[tokio::test]
async fn a_default_path_stops_before_a_level_the_identity_cannot_view() {
    let db = db().await;
    let a = insert_chain(&db).await;
    let ctx = chain_context(
        &db,
        &[
            "entity.chain_a.*",
            "entity.chain_b.*",
            "entity.chain_c.*",
            "entity.chain_d.*",
        ],
        &["b.c.d.e"],
    );

    let row = ctx.repo::<ChainA>().get_detail(a).await.unwrap();

    let b = row.related(ChainA::B).unwrap().unwrap();
    let c = b.related(ChainB::C).unwrap().unwrap();
    let d = c.related(ChainC::D).unwrap().unwrap();
    assert!(d.related(ChainD::E).is_err(), "the last level is not read");
}

// ---- choosing by Context ----

mod statuses {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "statuses")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod tickets {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "tickets")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub customer_id: i64,
        pub status_id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub title: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Customers = PlainDome<customers::Entity>;
type Statuses = PlainDome<statuses::Entity>;

/// Set by the app on the Context of the corporate screen.
struct CorporateScreen;

/// Customers named "法人…".
fn corporate(_ctx: &Context, q: LoadQuery<Customers>) -> FinderFuture<'_, Customers> {
    Box::pin(async move { Ok(q.filter(customers::Column::Name.like("法人%"))) })
}

/// Declares the Dome type `$dome` of tickets with the belongsTo `customer` and
/// `corporate_customer` on `customer_id`, and `status` on `status_id`.
macro_rules! tickets_dome {
    ($dome:ident) => {
        struct $dome;

        impl $dome {
            const CUSTOMER: BelongsToOf<Self, Customers> =
                BelongsToOf::new("customer", tickets::Column::CustomerId);
            const CORPORATE_CUSTOMER: BelongsToOf<Self, Customers> =
                BelongsToOf::new("corporate_customer", tickets::Column::CustomerId)
                    .finder(corporate);
            const STATUS: BelongsToOf<Self, Statuses> =
                BelongsToOf::new("status", tickets::Column::StatusId);
        }
    };
}

tickets_dome!(Tickets);
tickets_dome!(ReversedTickets);

impl Tickets {
    fn customer_for(ctx: &Context) -> BelongsToOf<Self, Customers> {
        if ctx.extension::<CorporateScreen>().is_some() {
            Self::CORPORATE_CUSTOMER
        } else {
            Self::CUSTOMER
        }
    }
}

impl ReversedTickets {
    fn customer_for(ctx: &Context) -> BelongsToOf<Self, Customers> {
        if ctx.extension::<CorporateScreen>().is_some() {
            Self::CORPORATE_CUSTOMER
        } else {
            Self::CUSTOMER
        }
    }
}

impl Dome for Tickets {
    type Entity = tickets::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, tickets::Entity>) -> DomeConfig<'_, tickets::Entity> {
        t.association(Self::CUSTOMER)
            .association(Self::CORPORATE_CUSTOMER)
            .association(Self::STATUS)
    }

    fn default_contain(&self, ctx: &Context) -> Vec<&'static str> {
        vec![Self::customer_for(ctx).name(), "status"]
    }
}

impl Dome for ReversedTickets {
    type Entity = tickets::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, tickets::Entity>) -> DomeConfig<'_, tickets::Entity> {
        t.association(Self::CORPORATE_CUSTOMER)
            .association(Self::CUSTOMER)
            .association(Self::STATUS)
    }

    fn default_contain(&self, ctx: &Context) -> Vec<&'static str> {
        vec![Self::customer_for(ctx).name(), "status"]
    }
}

/// A ticket of the customer "法人A" with the status "受付"; returns its id.
async fn insert_ticket(db: &DatabaseConnection) -> i64 {
    create_table(db, statuses::Entity).await;
    create_table(db, tickets::Entity).await;
    let customer = insert_customer(db, "法人A", true).await;
    let status = statuses::ActiveModel {
        name: Set("受付".to_string()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    tickets::ActiveModel {
        customer_id: Set(customer.id),
        status_id: Set(status.id),
        title: Set("問い合わせ".to_string()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
    .id
}

fn tickets_context<D: Dome>(db: &DatabaseConnection, dome: D, corporate: bool) -> Context {
    let mut r = registry();
    r.add(dome);
    r.add(Customers::new()).conventions();
    r.add(Statuses::new());
    r.verify();
    let ctx = context(db, user(ALL), r);
    if corporate {
        ctx.with_extension(CorporateScreen)
    } else {
        ctx
    }
}

#[tokio::test]
async fn the_default_contain_follows_the_screen_of_the_context() {
    let db = db().await;
    let id = insert_ticket(&db).await;

    let normal = tickets_context(&db, Tickets, false);
    let row = normal.repo::<Tickets>().get_detail(id).await.unwrap();
    assert_eq!(
        row.related(Tickets::CUSTOMER).unwrap().unwrap().name,
        "法人A"
    );
    assert!(row.related(Tickets::CORPORATE_CUSTOMER).is_err());
    assert_eq!(row.related(Tickets::STATUS).unwrap().unwrap().name, "受付");

    let corporate = tickets_context(&db, Tickets, true);
    let row = corporate.repo::<Tickets>().get_detail(id).await.unwrap();
    assert!(row.related(Tickets::CUSTOMER).is_err());
    assert_eq!(
        row.related(Tickets::CORPORATE_CUSTOMER)
            .unwrap()
            .unwrap()
            .name,
        "法人A"
    );

    let plain = normal.repo::<Tickets>().get(id).await.unwrap();
    assert_eq!(plain.title, "問い合わせ");
}

#[tokio::test]
async fn the_schema_lists_every_association_whatever_the_screen_contains() {
    let db = db().await;
    insert_ticket(&db).await;

    for corporate in [false, true] {
        let ctx = tickets_context(&db, Tickets, corporate);
        let schema = ctx.repo::<Tickets>().schema().await.unwrap();
        assert_eq!(
            relation_names(&schema),
            ["customer", "corporate_customer", "status"],
            "{corporate}"
        );
        let keys = [
            ("customer_id", "customers", "id"),
            ("status_id", "statuses", "id"),
        ];
        assert_eq!(foreign_keys(&schema), keys, "one per column, {corporate}");

        let ctx = tickets_context(&db, ReversedTickets, corporate);
        let schema = ctx.repo::<ReversedTickets>().schema().await.unwrap();
        assert_eq!(
            relation_names(&schema),
            ["corporate_customer", "customer", "status"],
            "in registration order, {corporate}"
        );
        assert_eq!(foreign_keys(&schema), keys);
    }
}

/// `customer_id` refers to a customer through `customer_by_id`, joined on a `binding_key`, and
/// through `customer`.
struct BoundTickets;

impl BoundTickets {
    const CUSTOMER_BY_ID: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer_by_id", tickets::Column::CustomerId)
            .binding_key(customers::Column::Id);
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", tickets::Column::CustomerId);
}

impl Dome for BoundTickets {
    type Entity = tickets::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, tickets::Entity>) -> DomeConfig<'_, tickets::Entity> {
        t.association(Self::CUSTOMER_BY_ID)
            .association(Self::CUSTOMER)
    }
}

#[tokio::test]
async fn two_belongs_to_that_name_the_primary_key_or_not_are_one_foreign_key() {
    let db = db().await;
    insert_ticket(&db).await;
    let ctx = tickets_context(&db, BoundTickets, false);

    let schema = ctx.repo::<BoundTickets>().schema().await.unwrap();

    assert_eq!(foreign_keys(&schema), [("customer_id", "customers", "id")]);
    assert_eq!(relation_names(&schema), ["customer_by_id", "customer"]);
}

/// Returns the default paths it is given.
struct Misconfigured(Vec<&'static str>);

impl Dome for Misconfigured {
    type Entity = tickets::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, tickets::Entity>) -> DomeConfig<'_, tickets::Entity> {
        t.association(BelongsToOf::<Self, Customers>::new(
            "customer",
            tickets::Column::CustomerId,
        ))
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        self.0.clone()
    }
}

#[tokio::test]
async fn an_empty_or_unregistered_level_of_a_default_path_is_an_error_only_when_read() {
    let db = db().await;
    let id = insert_ticket(&db).await;

    for path in ["nope", "customer.nope", "customer..x", ""] {
        let ctx = tickets_context(&db, Misconfigured(vec![path]), false);
        let repo = ctx.repo::<Misconfigured>();
        let res = repo.get_detail(id).await;
        assert!(is_usage_error(&res), "{path}: {res:?}");
        let schema = repo.schema().await.unwrap();
        assert_eq!(relation_names(&schema), ["customer"]);
    }
}
