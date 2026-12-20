//! `Dome::default_contain` and `Dome::schema_refs` choose, per request, the associations a detail
//! read contains and the belongsTo each schema foreign key refers to. A default path has no depth
//! limit and is checked against the registered associations when it is resolved.

use crate::common::Conventions;

use cakedome::Context;
use cakedome::association::{BelongsToOf, FinderFuture, LoadQuery};
use cakedome::dome::{DefaultDome, Dome, DomeConfig};
use cakedome::repo::RepoError;
use cakedome::schema::SchemaRefs;
use sea_orm::ActiveValue::Set;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection};

use crate::common::registry;
use crate::entities::{customers, master_tags};
use crate::schema_view::{field, relation_names};
use crate::support::{context, create_table, db, identity, insert_customer};

const ALL: &[&str] = &["entity.*"];

// ---- a path of four levels ----

/// Declares a table `$table` with the column `$fk` to the next one.
macro_rules! chain_table {
    ($module:ident, $table:literal, $fk:ident) => {
        mod $module {
            use sea_orm::entity::prelude::*;

            #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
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

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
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

struct ChainA;
struct ChainB;
struct ChainC;
struct ChainD;
type ChainE = DefaultDome<chain_e::Entity>;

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

    fn initialize(t: DomeConfig<'_, chain_a::Entity>) -> DomeConfig<'_, chain_a::Entity> {
        t.association(Self::B)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["b.c.d.e"]
    }
}

impl Dome for ChainB {
    type Entity = chain_b::Entity;

    fn initialize(t: DomeConfig<'_, chain_b::Entity>) -> DomeConfig<'_, chain_b::Entity> {
        t.association(Self::C)
    }
}

impl Dome for ChainC {
    type Entity = chain_c::Entity;

    fn initialize(t: DomeConfig<'_, chain_c::Entity>) -> DomeConfig<'_, chain_c::Entity> {
        t.association(Self::D)
    }
}

impl Dome for ChainD {
    type Entity = chain_d::Entity;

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

fn chain_context(db: &DatabaseConnection, patterns: &[&str]) -> Context {
    let mut r = registry();
    r.add(ChainA);
    r.add(ChainB);
    r.add(ChainC);
    r.add(ChainD);
    r.add(ChainE::new());
    r.verify();
    context(db, identity(patterns), r)
}

#[tokio::test]
async fn a_default_path_of_four_levels_is_read_to_the_end() {
    let db = db().await;
    let a = insert_chain(&db).await;
    let ctx = chain_context(&db, ALL);

    let row = ctx.repo::<ChainA>().get_detail(a).await.unwrap();

    let b = row.related(ChainA::B).unwrap().unwrap();
    let c = b.related(ChainB::C).unwrap().unwrap();
    let d = c.related(ChainC::D).unwrap().unwrap();
    let e = d.related(ChainD::E).unwrap().unwrap();
    assert_eq!(e.name, "末端");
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

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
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

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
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

type Customers = DefaultDome<customers::Entity>;
type Statuses = DefaultDome<statuses::Entity>;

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
tickets_dome!(PlainTickets);
tickets_dome!(CorporateRefTickets);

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

    fn initialize(t: DomeConfig<'_, tickets::Entity>) -> DomeConfig<'_, tickets::Entity> {
        t.association(Self::CUSTOMER)
            .association(Self::CORPORATE_CUSTOMER)
            .association(Self::STATUS)
    }

    fn default_contain(&self, ctx: &Context) -> Vec<&'static str> {
        vec![Self::customer_for(ctx).name(), "status"]
    }

    fn schema_refs(&self, ctx: &Context) -> SchemaRefs<Self> {
        SchemaRefs::new().reference(Self::customer_for(ctx))
    }
}

impl Dome for ReversedTickets {
    type Entity = tickets::Entity;

    fn initialize(t: DomeConfig<'_, tickets::Entity>) -> DomeConfig<'_, tickets::Entity> {
        t.association(Self::CORPORATE_CUSTOMER)
            .association(Self::CUSTOMER)
            .association(Self::STATUS)
    }

    fn default_contain(&self, ctx: &Context) -> Vec<&'static str> {
        vec![Self::customer_for(ctx).name(), "status"]
    }

    fn schema_refs(&self, ctx: &Context) -> SchemaRefs<Self> {
        SchemaRefs::new().reference(Self::customer_for(ctx))
    }
}

impl Dome for PlainTickets {
    type Entity = tickets::Entity;

    fn initialize(t: DomeConfig<'_, tickets::Entity>) -> DomeConfig<'_, tickets::Entity> {
        t.association(Self::CUSTOMER)
            .association(Self::CORPORATE_CUSTOMER)
            .association(Self::STATUS)
    }
}

impl Dome for CorporateRefTickets {
    type Entity = tickets::Entity;

    fn initialize(t: DomeConfig<'_, tickets::Entity>) -> DomeConfig<'_, tickets::Entity> {
        t.association(Self::CUSTOMER)
            .association(Self::CORPORATE_CUSTOMER)
            .association(Self::STATUS)
    }

    fn schema_refs(&self, _ctx: &Context) -> SchemaRefs<Self> {
        SchemaRefs::new().reference(Self::CORPORATE_CUSTOMER)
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
    let ctx = context(db, identity(ALL), r);
    if corporate {
        ctx.with_extension(CorporateScreen)
    } else {
        ctx
    }
}

type Reference = Option<(String, String)>;

fn refers(target: &str, relation: &str) -> Reference {
    Some((target.to_string(), relation.to_string()))
}

/// The relation names of a schema and the reference (target, association) of `customer_id` and
/// `status_id`.
async fn schema_of<D: Dome>(ctx: &Context) -> (Vec<String>, [Reference; 2]) {
    let schema = ctx.repo::<D>().schema().build().await.unwrap();
    let reference = |name: &str| {
        field(&schema.fields, name)
            .reference
            .map(|(target, relation)| (target.to_string(), relation.to_string()))
    };
    (
        relation_names(&schema)
            .into_iter()
            .map(str::to_string)
            .collect(),
        [reference("customer_id"), reference("status_id")],
    )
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
async fn the_schema_relations_and_refs_follow_the_screen_of_the_context() {
    let db = db().await;
    insert_ticket(&db).await;

    for corporate in [false, true, false] {
        let expected = if corporate {
            "corporate_customer"
        } else {
            "customer"
        };
        let (relations, refs) =
            schema_of::<Tickets>(&tickets_context(&db, Tickets, corporate)).await;
        assert_eq!(relations, [expected, "status"], "{corporate}");
        assert_eq!(
            refs,
            [refers("customers", expected), refers("statuses", "status")],
            "{corporate}"
        );

        let (relations, refs) =
            schema_of::<ReversedTickets>(&tickets_context(&db, ReversedTickets, corporate)).await;
        assert_eq!(relations, [expected, "status"], "reversed, {corporate}");
        assert_eq!(
            refs,
            [refers("customers", expected), refers("statuses", "status")],
            "reversed, {corporate}"
        );
    }
}

#[tokio::test]
async fn a_foreign_key_with_two_associations_gets_a_ref_only_when_one_is_chosen() {
    let db = db().await;
    insert_ticket(&db).await;

    let plain = tickets_context(&db, PlainTickets, false);
    let (relations, refs) = schema_of::<PlainTickets>(&plain).await;
    assert!(relations.is_empty(), "{relations:?}");
    assert_eq!(refs, [None, refers("statuses", "status")]);

    let contained = plain
        .repo::<PlainTickets>()
        .schema()
        .contain(PlainTickets::CUSTOMER)
        .build()
        .await
        .unwrap();
    assert_eq!(field(&contained.fields, "customer_id").reference, None);

    let chosen = tickets_context(&db, CorporateRefTickets, false);
    let (_, refs) = schema_of::<CorporateRefTickets>(&chosen).await;
    assert_eq!(
        refs,
        [
            refers("customers", "corporate_customer"),
            refers("statuses", "status")
        ]
    );
}

type Tags = DefaultDome<master_tags::Entity>;

/// `customer_id` refers to a customer, or (in old data) to a tag; the Identity of
/// `mixed_context` cannot view tags.
struct MixedTickets;
/// The same, choosing the tag association for the schema.
struct LegacyRefTickets;

macro_rules! mixed_tickets_dome {
    ($dome:ident, $refs:expr) => {
        impl $dome {
            const CUSTOMER: BelongsToOf<Self, Customers> =
                BelongsToOf::new("customer", tickets::Column::CustomerId);
            const LEGACY_CUSTOMER: BelongsToOf<Self, Tags> =
                BelongsToOf::new("legacy_customer", tickets::Column::CustomerId);
        }

        impl Dome for $dome {
            type Entity = tickets::Entity;

            fn initialize(t: DomeConfig<'_, tickets::Entity>) -> DomeConfig<'_, tickets::Entity> {
                t.association(Self::CUSTOMER)
                    .association(Self::LEGACY_CUSTOMER)
            }

            fn schema_refs(&self, _ctx: &Context) -> SchemaRefs<Self> {
                $refs
            }
        }
    };
}

mixed_tickets_dome!(MixedTickets, SchemaRefs::new());
mixed_tickets_dome!(
    LegacyRefTickets,
    SchemaRefs::new().reference(Self::LEGACY_CUSTOMER)
);

fn mixed_context<D: Dome>(db: &DatabaseConnection, dome: D) -> Context {
    let mut r = registry();
    r.add(dome);
    r.add(Customers::new()).conventions();
    r.add(Tags::new()).conventions();
    r.verify();
    context(db, identity(&["entity.tickets.*", "entity.customers.*"]), r)
}

#[tokio::test]
async fn an_unusable_chosen_association_leaves_the_ref_out_without_falling_back() {
    let db = db().await;
    insert_ticket(&db).await;

    let (_, refs) = schema_of::<MixedTickets>(&mixed_context(&db, MixedTickets)).await;
    assert_eq!(refs[0], None);

    let (_, refs) = schema_of::<LegacyRefTickets>(&mixed_context(&db, LegacyRefTickets)).await;
    assert_eq!(refs[0], None);
}

/// `customer_id` refers to a customer through `customer_by_id`, joined on a `binding_key`, and
/// through `customer`; the schema chooses `customer_by_id`.
struct BoundTickets;

impl BoundTickets {
    const CUSTOMER_BY_ID: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer_by_id", tickets::Column::CustomerId)
            .binding_key(customers::Column::Id);
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", tickets::Column::CustomerId);
    const STATUS: BelongsToOf<Self, Statuses> =
        BelongsToOf::new("status", tickets::Column::StatusId);
}

impl Dome for BoundTickets {
    type Entity = tickets::Entity;

    fn initialize(t: DomeConfig<'_, tickets::Entity>) -> DomeConfig<'_, tickets::Entity> {
        t.association(Self::CUSTOMER_BY_ID)
            .association(Self::CUSTOMER)
            .association(Self::STATUS)
    }

    fn schema_refs(&self, _ctx: &Context) -> SchemaRefs<Self> {
        SchemaRefs::new().reference(Self::CUSTOMER_BY_ID)
    }
}

struct OnlyBoundTickets;

impl OnlyBoundTickets {
    const CUSTOMER_BY_ID: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer_by_id", tickets::Column::CustomerId)
            .binding_key(customers::Column::Id);
    const STATUS: BelongsToOf<Self, Statuses> =
        BelongsToOf::new("status", tickets::Column::StatusId);
}

impl Dome for OnlyBoundTickets {
    type Entity = tickets::Entity;

    fn initialize(t: DomeConfig<'_, tickets::Entity>) -> DomeConfig<'_, tickets::Entity> {
        t.association(Self::CUSTOMER_BY_ID)
            .association(Self::STATUS)
    }
}

#[tokio::test]
async fn a_binding_key_association_gives_no_ref_and_no_other_is_taken() {
    let db = db().await;
    insert_ticket(&db).await;

    let (_, chosen) = schema_of::<BoundTickets>(&tickets_context(&db, BoundTickets, false)).await;
    let (_, only) =
        schema_of::<OnlyBoundTickets>(&tickets_context(&db, OnlyBoundTickets, false)).await;

    assert_eq!(chosen, [None, refers("statuses", "status")]);
    assert_eq!(only, [None, refers("statuses", "status")]);
}

/// Returns the default paths it is given.
struct Misconfigured(Vec<&'static str>);

impl Dome for Misconfigured {
    type Entity = tickets::Entity;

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
async fn an_empty_or_unregistered_level_of_a_default_path_is_an_error() {
    let db = db().await;
    let id = insert_ticket(&db).await;

    for path in ["nope", "customer.nope", "customer..x", ""] {
        let ctx = tickets_context(&db, Misconfigured(vec![path]), false);
        let res = ctx.repo::<Misconfigured>().get_detail(id).await;
        assert!(matches!(res, Err(RepoError::Db(_))), "{path}: {res:?}");
    }
}
