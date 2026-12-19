//! Registration checks without a DB: binding key types, `RepoConfig`
//! settings, association labels, `default_contain` of later levels and the small `layer` functions.

mod common;

use crate::common::Conventions;
use std::any::Any;

use cakedome::DefaultRepo;
use cakedome::association::{
    Association, AssociationType, BelongsToOf, Cardinality, HasManyOf, HasOneOf, ManyToManyOf,
    RelationInfo, RelationKind, SortOrder,
};
use cakedome::defaults::DynamicDefault;
use cakedome::messages::Messages;
use cakedome::meta::FieldKind;
use cakedome::policy::{BasicIdentity, PermissionSet};
use cakedome::registry::{Registry, RepoConfig};
use cakedome::repo::RepoError;
use cakedome::{Context, layer};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition};
use serde_json::{Value as Json, json};

mod lines {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "lines")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub product_id: i64,
        pub other_id: i64,
        pub product_no: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        #[sea_orm(column_type = "Text", nullable)]
        pub note: Option<String>,
        pub quantity: i32,
        pub flag: bool,
        pub at: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod products {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "products")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub no: i64,
        pub line_id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        #[sea_orm(column_type = "Text")]
        pub memo: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod master_kinds {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "master_kinds")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub code: String,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod notes {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "notes")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub body: String,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod accounts {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "accounts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub public_id: Uuid,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub username: String,
        pub employee_no: i64,
        pub is_admin: bool,
        pub joined_at: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod posts {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "posts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub account_id: i64,
        pub author_key: Uuid,
        pub reviewer_no: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub title: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod groups {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "groups")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub code: Uuid,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub label: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod account_groups {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "account_groups")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub public_id: Uuid,
        pub group_code: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod comments {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "comments")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub post_id: Option<i64>,
        pub account_id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub body: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod post_groups {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "post_groups")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub post_id: i64,
        pub group_id: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Lines = DefaultRepo<lines::Entity>;
type Products = DefaultRepo<products::Entity>;
type Accounts = DefaultRepo<accounts::Entity>;
type Posts = DefaultRepo<posts::Entity>;
type Groups = DefaultRepo<groups::Entity>;
type AccountGroups = DefaultRepo<account_groups::Entity>;
type Comments = DefaultRepo<comments::Entity>;
type PostGroups = DefaultRepo<post_groups::Entity>;

#[test]
fn text_columns_keep_their_field_kind() {
    let mut r = common::registry();
    r.add(Lines::new()).conventions();
    let fields = r.fields_of::<lines::Entity>().unwrap();
    assert_eq!(
        fields.iter().find(|f| f.name == "note").unwrap().kind,
        FieldKind::Text
    );
}

// ---- binding key types ----

const AUTHOR: BelongsToOf<Posts, Accounts> = BelongsToOf::new("author", posts::Column::AccountId);
const POSTS: HasManyOf<Accounts, Posts> = HasManyOf::new("posts", posts::Column::AccountId);

fn bound_registry(f: impl FnOnce(&mut Registry)) -> Registry {
    let mut r = common::registry();
    f(&mut r);
    r.add(Groups::new()).conventions();
    r.add(AccountGroups::new()).conventions();
    r
}

#[test]
fn association_lookup_preserves_names_direction_and_registration_order() {
    const REVIEWER: BelongsToOf<Posts, Accounts> =
        BelongsToOf::new("reviewer", posts::Column::ReviewerNo);
    const PARENT: BelongsToOf<Posts, Posts> = BelongsToOf::new("parent", posts::Column::ReviewerNo);
    let mut r = common::registry();
    r.add(Posts::new())
        .conventions()
        .association(AUTHOR)
        .association(PARENT)
        .association(REVIEWER);
    r.add(Accounts::new()).conventions().association(POSTS);
    r.add(Products::new()).conventions();
    r.verify();

    assert_eq!(r.associations("posts").unwrap().len(), 3);
    assert!(r.associations("products").unwrap().is_empty());
    assert!(r.associations("missing").is_none());
    assert_eq!(
        r.association("posts", "author").unwrap().target(),
        "accounts"
    );
    assert!(r.association("accounts", "author").is_none());
    assert!(r.association("missing", "author").is_none());
    assert_eq!(
        r.associations_between("posts", "accounts")
            .map(|a| a.name())
            .collect::<Vec<_>>(),
        ["author", "reviewer"]
    );
    assert_eq!(
        r.incoming_associations("posts")
            .map(|(source, a)| (source.name.as_str(), a.name()))
            .collect::<Vec<_>>(),
        [("posts", "parent"), ("accounts", "posts")]
    );
    assert_eq!(r.associations_between("accounts", "products").count(), 0);
    assert_eq!(r.incoming_associations("missing").count(), 0);
}

// ---- several declarations on the same rows ----

const COMMENTS: HasManyOf<Posts, Comments> = HasManyOf::new("comments", comments::Column::PostId);
const POST_GROUPS: ManyToManyOf<Posts, PostGroups, Groups> = ManyToManyOf::new(
    "groups",
    post_groups::Column::PostId,
    post_groups::Column::GroupId,
);

fn some_comments() -> Condition {
    Condition::all().add(comments::Column::AccountId.eq(1))
}

fn managed(
    posts: impl FnOnce(RepoConfig<'_, posts::Entity>),
    accounts: impl FnOnce(RepoConfig<'_, accounts::Entity>),
) -> Registry {
    let mut r = common::registry();
    accounts(r.add(Accounts::new()).conventions());
    r.add(Comments::new()).conventions();
    r.add(Groups::new()).conventions();
    r.add(PostGroups::new()).conventions();
    posts(r.add(Posts::new()).conventions());
    r
}

fn info_of(r: &Registry, name: &str) -> RelationInfo {
    r.association("posts", name).unwrap().info()
}

#[test]
fn several_declarations_on_the_same_rows_are_accepted_and_report_their_filter() {
    const SOME: HasManyOf<Posts, Comments> =
        HasManyOf::new("some_comments", comments::Column::PostId).filter(some_comments);
    const SORTED: HasManyOf<Posts, Comments> =
        HasManyOf::new("sorted_comments", comments::Column::PostId)
            .sort(&[(comments::Column::Id, SortOrder::Desc)]);
    const LATEST: HasOneOf<Posts, Comments> = HasOneOf::new("latest", comments::Column::PostId);
    const MORE_GROUPS: ManyToManyOf<Posts, PostGroups, Groups> = ManyToManyOf::new(
        "more_groups",
        post_groups::Column::PostId,
        post_groups::Column::GroupId,
    );
    let r = managed(
        |c| {
            c.association(AUTHOR)
                .association(COMMENTS)
                .association(SOME)
                .association(SORTED)
                .association(LATEST)
                .association(POST_GROUPS)
                .association(MORE_GROUPS);
        },
        |_| {},
    );
    r.verify();

    let flags = |name| {
        let info = info_of(&r, name);
        (info.filtered, info.finder)
    };
    assert_eq!(flags("comments"), (false, false));
    assert_eq!(flags("some_comments"), (true, false));
    assert_eq!(flags("sorted_comments"), (false, false));
    assert_eq!(flags("latest"), (false, false));
    assert_eq!(flags("groups"), (false, false));
    assert_eq!(flags("more_groups"), (false, false));
}

#[test]
fn matching_binding_keys_are_accepted() {
    const BY_KEY: BelongsToOf<Posts, Accounts, uuid::Uuid> =
        BelongsToOf::new("by_key", posts::Column::AuthorKey)
            .binding_key(accounts::Column::PublicId);
    const BY_NO: BelongsToOf<Posts, Accounts, i64> =
        BelongsToOf::new("by_no", posts::Column::ReviewerNo)
            .binding_key(accounts::Column::EmployeeNo);
    const WRITTEN: HasManyOf<Accounts, Posts, uuid::Uuid> =
        HasManyOf::new("written", posts::Column::AuthorKey).binding_key(accounts::Column::PublicId);
    const GROUPS: ManyToManyOf<Accounts, AccountGroups, Groups, uuid::Uuid, uuid::Uuid> =
        ManyToManyOf::new(
            "groups",
            account_groups::Column::PublicId,
            account_groups::Column::GroupCode,
        )
        .binding_key(accounts::Column::PublicId)
        .target_binding_key(groups::Column::Code);
    bound_registry(|r| {
        r.add(Accounts::new())
            .conventions()
            .association(WRITTEN)
            .association(GROUPS);
        r.add(Posts::new())
            .conventions()
            .association(BY_KEY)
            .association(BY_NO);
    })
    .verify();
}

#[test]
#[should_panic(
    expected = "posts.author_key: foreign key column type uuid does not match bindingKey column accounts.employee_no of type big_integer"
)]
fn belongs_to_foreign_key_of_another_type_than_the_binding_key_panics() {
    const BAD: BelongsToOf<Posts, Accounts, i64> =
        BelongsToOf::new("bad", posts::Column::AuthorKey).binding_key(accounts::Column::EmployeeNo);
    bound_registry(|r| {
        r.add(Accounts::new()).conventions();
        r.add(Posts::new()).conventions().association(BAD);
    })
    .verify();
}

#[test]
#[should_panic(
    expected = "posts.reviewer_no: association value type uuid does not match bindingKey column accounts.employee_no of type big_integer"
)]
fn belongs_to_value_type_that_does_not_match_the_binding_key_panics() {
    const BAD: BelongsToOf<Posts, Accounts, uuid::Uuid> =
        BelongsToOf::new("bad", posts::Column::ReviewerNo)
            .binding_key(accounts::Column::EmployeeNo);
    bound_registry(|r| {
        r.add(Accounts::new()).conventions();
        r.add(Posts::new()).conventions().association(BAD);
    })
    .verify();
}

#[test]
#[should_panic(
    expected = "bindingKey column accounts.is_admin has type boolean, which is not usable as a key"
)]
fn binding_key_on_a_boolean_column_panics() {
    const BAD: BelongsToOf<Posts, Accounts, i64> =
        BelongsToOf::new("bad", posts::Column::ReviewerNo).binding_key(accounts::Column::IsAdmin);
    bound_registry(|r| {
        r.add(Accounts::new()).conventions();
        r.add(Posts::new()).conventions().association(BAD);
    })
    .verify();
}

#[test]
#[should_panic(
    expected = "bindingKey column accounts.joined_at has type datetime, which is not usable as a key"
)]
fn binding_key_on_a_datetime_column_panics() {
    const BAD: BelongsToOf<Posts, Accounts, i64> =
        BelongsToOf::new("bad", posts::Column::ReviewerNo).binding_key(accounts::Column::JoinedAt);
    bound_registry(|r| {
        r.add(Accounts::new()).conventions();
        r.add(Posts::new()).conventions().association(BAD);
    })
    .verify();
}

#[test]
#[should_panic(
    expected = "posts.author_key: foreign key column type uuid does not match bindingKey column accounts.employee_no of type big_integer"
)]
fn has_many_foreign_key_of_another_type_than_the_binding_key_panics() {
    const BAD: HasManyOf<Accounts, Posts, i64> =
        HasManyOf::new("bad", posts::Column::AuthorKey).binding_key(accounts::Column::EmployeeNo);
    bound_registry(|r| {
        r.add(Accounts::new()).conventions().association(BAD);
        r.add(Posts::new()).conventions();
    })
    .verify();
}

#[test]
#[should_panic(
    expected = "posts.author_key: association value type big_integer does not match bindingKey column accounts.public_id of type uuid"
)]
fn has_many_value_type_that_does_not_match_the_binding_key_panics() {
    const BAD: HasManyOf<Accounts, Posts, i64> =
        HasManyOf::new("bad", posts::Column::AuthorKey).binding_key(accounts::Column::PublicId);
    bound_registry(|r| {
        r.add(Accounts::new()).conventions().association(BAD);
        r.add(Posts::new()).conventions();
    })
    .verify();
}

#[test]
#[should_panic(
    expected = "account_groups.public_id: foreign key column type uuid does not match bindingKey column accounts.employee_no of type big_integer"
)]
fn many_to_many_join_column_of_another_type_than_the_binding_key_panics() {
    const BAD: ManyToManyOf<Accounts, AccountGroups, Groups, i64, uuid::Uuid> = ManyToManyOf::new(
        "bad",
        account_groups::Column::PublicId,
        account_groups::Column::GroupCode,
    )
    .binding_key(accounts::Column::EmployeeNo)
    .target_binding_key(groups::Column::Code);
    bound_registry(|r| {
        r.add(Accounts::new()).conventions().association(BAD);
    })
    .verify();
}

#[test]
#[should_panic(
    expected = "account_groups.group_code: foreign key column type uuid does not match bindingKey column groups.id of type big_integer"
)]
fn many_to_many_target_join_column_of_another_type_than_the_binding_key_panics() {
    const BAD: ManyToManyOf<Accounts, AccountGroups, Groups, uuid::Uuid, i64> = ManyToManyOf::new(
        "bad",
        account_groups::Column::PublicId,
        account_groups::Column::GroupCode,
    )
    .binding_key(accounts::Column::PublicId)
    .target_binding_key(groups::Column::Id);
    bound_registry(|r| {
        r.add(Accounts::new()).conventions().association(BAD);
    })
    .verify();
}

#[test]
#[should_panic(
    expected = "account_groups.group_code: association value type big_integer does not match bindingKey column groups.code of type uuid"
)]
fn many_to_many_target_value_type_that_does_not_match_panics() {
    const BAD: ManyToManyOf<Accounts, AccountGroups, Groups, uuid::Uuid, i64> = ManyToManyOf::new(
        "bad",
        account_groups::Column::PublicId,
        account_groups::Column::GroupCode,
    )
    .binding_key(accounts::Column::PublicId)
    .target_binding_key(groups::Column::Code);
    bound_registry(|r| {
        r.add(Accounts::new()).conventions().association(BAD);
    })
    .verify();
}

#[test]
fn string_binding_keys_are_accepted_on_both_sides_of_a_join() {
    const BY_NAME: BelongsToOf<Posts, Accounts, String> =
        BelongsToOf::new("by_name", posts::Column::Title).binding_key(accounts::Column::Username);
    const TITLED: HasManyOf<Accounts, Posts, String> =
        HasManyOf::new("titled", posts::Column::Title).binding_key(accounts::Column::Username);
    // `accounts` stands in for a join table.
    const LABELS: ManyToManyOf<Posts, Accounts, Groups, String, String> = ManyToManyOf::new(
        "labels",
        accounts::Column::Username,
        accounts::Column::Username,
    )
    .binding_key(posts::Column::Title)
    .target_binding_key(groups::Column::Label);
    let r = bound_registry(|r| {
        r.add(Accounts::new()).conventions().association(TITLED);
        r.add(Posts::new())
            .conventions()
            .association(BY_NAME)
            .association(LABELS);
    });
    r.verify();
}

#[test]
#[should_panic(
    expected = "posts.account_id: foreign key column type big_integer does not match bindingKey column accounts.username of type string"
)]
fn an_integer_foreign_key_to_a_string_binding_key_panics() {
    const BAD: BelongsToOf<Posts, Accounts, String> =
        BelongsToOf::new("bad", posts::Column::AccountId).binding_key(accounts::Column::Username);
    bound_registry(|r| {
        r.add(Accounts::new()).conventions();
        r.add(Posts::new()).conventions().association(BAD);
    })
    .verify();
}

#[test]
#[should_panic(
    expected = "bindingKey column products.memo has type text, which is not usable as a key (big_integer, uuid, string)"
)]
fn a_text_binding_key_is_rejected() {
    const BAD: BelongsToOf<Lines, Products, String> =
        BelongsToOf::new("bad", lines::Column::Name).binding_key(products::Column::Memo);
    let mut r = common::registry();
    r.add(Products::new()).conventions();
    r.add(Lines::new()).conventions().association(BAD);
    r.verify();
}

// ---- RepoConfig settings ----

#[derive(Debug, PartialEq)]
struct Tag(&'static str);

#[derive(Debug, PartialEq)]
struct Other(i32);

#[test]
fn extension_is_read_by_table_name_and_by_meta() {
    let mut r = common::registry();
    r.add(Products::new())
        .conventions()
        .extension(Tag("first"))
        .extension(Other(1))
        .extension(Tag("second"));

    assert_eq!(r.extension::<Tag>("products"), Some(&Tag("second")));
    assert_eq!(r.extension::<Other>("products"), Some(&Other(1)));
    let meta = r.meta_of::<products::Entity>().unwrap();
    assert_eq!(meta.extension::<Tag>(), Some(&Tag("second")));
    assert_eq!(r.extension::<Tag>("lines"), None);
}

#[test]
fn api_is_true_by_default_and_api_false_hides_the_entity() {
    let mut r = common::registry();
    r.add(Products::new()).conventions();
    r.add(Lines::new()).conventions().api(false);
    assert!(r.meta_of::<products::Entity>().unwrap().api);
    assert!(!r.meta_of::<lines::Entity>().unwrap().api);
}

#[test]
fn unique_ignores_empty_and_repeated_groups_and_survives_other_settings() {
    let mut r = common::registry();
    r.add(Products::new())
        .conventions()
        .unique([])
        .unique([products::Column::Name, products::Column::No])
        .unique([products::Column::Name, products::Column::No]);
    assert_eq!(
        r.meta_of::<products::Entity>().unwrap().uniques,
        [vec!["name", "no"]]
    );

    r.add(Lines::new())
        .conventions()
        .unique([lines::Column::Name])
        .hard_delete();
    assert_eq!(
        r.meta_of::<lines::Entity>().unwrap().uniques,
        [vec!["name"]]
    );
}

#[test]
fn an_empty_unique_adds_nothing() {
    let mut r = common::registry();
    r.add(Products::new()).conventions().unique([]);
    assert!(r.meta_of::<products::Entity>().unwrap().uniques.is_empty());
}

#[test]
fn association_labels_are_read_from_the_declaration() {
    const POSTS_LABELLED: HasManyOf<Accounts, Posts> =
        HasManyOf::new("posts", posts::Column::AccountId).label("投稿");
    const LATEST: HasOneOf<Accounts, Posts> =
        HasOneOf::new("latest", posts::Column::AccountId).label("最新の投稿");
    const GROUPS_LABELLED: ManyToManyOf<Accounts, AccountGroups, Groups> = ManyToManyOf::new(
        "groups",
        account_groups::Column::PublicId,
        account_groups::Column::GroupCode,
    )
    .label("所属");
    const PLAIN_POSTS: HasManyOf<Accounts, Posts> =
        HasManyOf::new("plain_posts", posts::Column::AccountId);
    const PLAIN_LATEST: HasOneOf<Accounts, Posts> =
        HasOneOf::new("plain_latest", posts::Column::AccountId);
    const PLAIN_GROUPS: ManyToManyOf<Accounts, AccountGroups, Groups> = ManyToManyOf::new(
        "plain_groups",
        account_groups::Column::PublicId,
        account_groups::Column::GroupCode,
    );

    let mut r = common::registry();
    r.add(Accounts::new())
        .conventions()
        .association(POSTS_LABELLED)
        .association(LATEST)
        .association(GROUPS_LABELLED)
        .association(PLAIN_POSTS)
        .association(PLAIN_LATEST)
        .association(PLAIN_GROUPS);
    r.add(Posts::new()).conventions().association(AUTHOR);

    let label_of = |entity: &[std::sync::Arc<dyn Association>], name: &str| {
        let a = entity.iter().find(|a| a.name() == name).unwrap();
        assert_eq!(a.label(), a.info().label);
        a.label()
    };
    let accounts = r.relations_of::<accounts::Entity>().unwrap();
    assert_eq!(label_of(accounts, "posts"), Some("投稿"));
    assert_eq!(label_of(accounts, "latest"), Some("最新の投稿"));
    assert_eq!(label_of(accounts, "groups"), Some("所属"));
    assert_eq!(label_of(accounts, "plain_posts"), None);
    assert_eq!(label_of(accounts, "plain_latest"), None);
    assert_eq!(label_of(accounts, "plain_groups"), None);
    // belongsTo has no label of its own
    assert_eq!(
        label_of(r.relations_of::<posts::Entity>().unwrap(), "author"),
        None
    );
}

// ---- default_contain of later levels ----

fn nested(path: &'static str) -> Registry {
    let mut r = common::registry();
    r.add(Accounts::new()).conventions().association(POSTS);
    r.add(Posts::new())
        .conventions()
        .association(AUTHOR)
        .default_contain([path]);
    r
}

#[test]
fn default_contain_accepts_three_levels() {
    nested("author.posts.author").verify();
}

#[test]
#[should_panic(
    expected = "posts: default_contain author.posts.nope: nope is not registered on posts"
)]
fn default_contain_checks_the_third_level_against_the_second_target() {
    nested("author.posts.nope").verify();
}

/// A custom association whose target is never registered and whose `verify` does not check it.
#[derive(Debug)]
struct Ghost;

#[async_trait]
impl Association for Ghost {
    fn name(&self) -> &'static str {
        "ghost"
    }

    fn target(&self) -> &'static str {
        "nowhere"
    }

    fn info(&self) -> RelationInfo {
        RelationInfo {
            name: "ghost",
            kind: RelationKind::Custom("ghost"),
            target: "nowhere",
            through: None,
            foreign_key: "id",
            target_foreign_key: None,
            binding_key: None,
            target_binding_key: None,
            label: None,
            filtered: false,
            finder: false,
            sort: Vec::new(),
        }
    }

    fn cardinality(&self) -> Cardinality {
        Cardinality::One
    }

    fn verify(&self, _owner: &cakedome::registry::EntityMeta, _registry: &Registry) {}

    async fn usable(&self, _ctx: &Context) -> Result<bool, RepoError> {
        Ok(true)
    }

    fn association_type(&self) -> AssociationType {
        AssociationType::ManyToOne
    }

    async fn matching_condition(
        &self,
        _ctx: &Context,
        target: Condition,
    ) -> Result<Condition, RepoError> {
        Ok(target)
    }

    fn typed_contain(&self) -> Box<dyn Any + Send + Sync> {
        Box::new(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[test]
fn default_contain_does_not_check_beyond_an_unregistered_target() {
    let mut r = common::registry();
    r.add(Posts::new())
        .conventions()
        .add_association(Ghost)
        .default_contain(["ghost.anything"]);
    r.verify();
}

// ---- layer ----

#[test]
fn json_to_value_converts_to_the_column_type() {
    let fields = common::fields::<lines::Entity>();
    let field = |name: &str| fields.iter().find(|f| f.name == name).unwrap();
    let messages = Messages::default();

    assert_eq!(
        layer::json_to_value(field("quantity"), &json!(5), &messages).unwrap(),
        sea_orm::Value::from(5_i32)
    );
    assert_eq!(
        layer::json_to_value(field("name"), &json!("品目"), &messages).unwrap(),
        sea_orm::Value::from("品目".to_string())
    );
    assert_eq!(
        layer::json_to_value(field("note"), &Json::Null, &messages).unwrap(),
        sea_orm::Value::String(None)
    );
}

#[test]
fn json_to_value_reports_code_message_and_values() {
    let fields = common::fields::<lines::Entity>();
    let field = |name: &str| fields.iter().find(|f| f.name == name).unwrap();
    let messages = Messages::default();

    let (code, text, values) =
        layer::json_to_value(field("quantity"), &json!("x"), &messages).unwrap_err();
    assert_eq!(code, "type");
    assert_eq!(text, "The value has an invalid format");
    assert!(values.is_empty());

    let (code, _, _) = layer::json_to_value(field("name"), &Json::Null, &messages).unwrap_err();
    assert_eq!(code, "required");

    let long = "あ".repeat(51);
    let (code, text, values) =
        layer::json_to_value(field("name"), &json!(long), &messages).unwrap_err();
    assert_eq!(code, "max_length");
    assert_eq!(text, "Must be at most 50 characters");
    assert_eq!(values["max"], json!(50));
    assert_eq!(values["unit"], json!("chars"));

    let custom = Messages::new(&[("type", "bad value")]);
    let (_, text, _) = layer::json_to_value(field("quantity"), &json!("x"), &custom).unwrap_err();
    assert_eq!(text, "bad value");
}

#[test]
fn active_filter_is_some_only_for_an_activatable_table() {
    let filter =
        layer::active_filter::<master_kinds::Entity>(&common::meta::<master_kinds::Entity>());
    assert_eq!(filter, Some(master_kinds::Column::IsActive.eq(true)));
    assert!(layer::active_filter::<notes::Entity>(&common::meta::<notes::Entity>()).is_none());
    assert!(layer::active_filter::<lines::Entity>(&common::meta::<lines::Entity>()).is_none());
}

struct Fixed(&'static str);

#[async_trait]
impl DynamicDefault for Fixed {
    async fn value(&self, _ctx: &Context) -> Result<Json, RepoError> {
        Ok(json!(self.0))
    }
}

#[tokio::test]
async fn dynamic_defaults_are_returned_in_registration_order() {
    let mut r = common::registry();
    r.add(Lines::new())
        .conventions()
        .default_from(lines::Column::Name, Fixed("first"))
        .default_from(lines::Column::Note, Fixed("note"))
        .default_from(lines::Column::Name, Fixed("second"));

    let defaults = layer::dynamic_defaults::<lines::Entity>(&r);
    let columns: Vec<_> = defaults.iter().map(|(c, _)| *c).collect();
    assert_eq!(columns, ["note", "name"]);
    let ctx = common::context(BasicIdentity::user(1, None, PermissionSet::new(["*"])));
    assert_eq!(defaults[1].1.value(&ctx).await.unwrap(), json!("second"));

    assert!(layer::dynamic_defaults::<products::Entity>(&r).is_empty());
    assert!(layer::dynamic_defaults::<lines::Entity>(&common::registry()).is_empty());
}

#[test]
fn repo_of_returns_the_arc_that_add_holds() {
    let mut r = common::registry();
    let config = r.add(Products::new()).conventions();
    let from_config = layer::repo_of::<Products>(&config);
    let registered = r.repo::<Products>().unwrap();
    assert!(std::sync::Arc::ptr_eq(&from_config, &registered));
}

// ---- declarations added with add_association ----

mod coded_targets {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "coded_targets")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub key: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod coded_refs {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "coded_refs")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub target_key: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

macro_rules! other_repo {
    ($name:ident, $entity:ty) => {
        struct $name;
        impl cakedome::repo::Repo for $name {
            type Entity = $entity;
        }
        impl cakedome::policy::TablePolicy for $name {}
        impl cakedome::policy::EntityPolicy for $name {}
    };
}

other_repo!(OtherPosts, posts::Entity);
other_repo!(OtherAccounts, accounts::Entity);
other_repo!(OtherAccountGroups, account_groups::Entity);

#[test]
fn a_matching_declaration_added_with_add_association_passes_verify() {
    const AUTHOR_OK: BelongsToOf<Posts, Accounts> =
        BelongsToOf::new("author_ok", posts::Column::AccountId);
    const GROUPS_OK: ManyToManyOf<Accounts, AccountGroups, Groups, uuid::Uuid, uuid::Uuid> =
        ManyToManyOf::new(
            "groups_ok",
            account_groups::Column::PublicId,
            account_groups::Column::GroupCode,
        )
        .binding_key(accounts::Column::PublicId)
        .target_binding_key(groups::Column::Code);
    let mut r = bound_registry(|_| {});
    r.add(Accounts::new())
        .conventions()
        .add_association(GROUPS_OK);
    r.add(Posts::new()).conventions().add_association(AUTHOR_OK);
    r.verify();
}

#[test]
#[should_panic(expected = "own type")]
fn belongs_to_with_another_own_type_added_with_add_association_panics() {
    const BAD: BelongsToOf<OtherPosts, Accounts> =
        BelongsToOf::new("bad", posts::Column::AccountId);
    let mut r = bound_registry(|_| {});
    r.add(Accounts::new()).conventions();
    r.add(Posts::new()).conventions().add_association(BAD);
    r.verify();
}

#[test]
#[should_panic(expected = "target type")]
fn belongs_to_with_another_target_type_added_with_add_association_panics() {
    const BAD: BelongsToOf<Posts, OtherAccounts> =
        BelongsToOf::new("bad", posts::Column::AccountId);
    let mut r = bound_registry(|_| {});
    r.add(Accounts::new()).conventions();
    r.add(Posts::new()).conventions().add_association(BAD);
    r.verify();
}

#[test]
#[should_panic(expected = "join table type")]
fn many_to_many_with_another_join_table_type_added_with_add_association_panics() {
    const BAD: ManyToManyOf<Accounts, OtherAccountGroups, Groups> = ManyToManyOf::new(
        "bad",
        account_groups::Column::PublicId,
        account_groups::Column::GroupCode,
    );
    let mut r = bound_registry(|_| {});
    r.add(Accounts::new()).conventions().add_association(BAD);
    r.verify();
}

#[test]
#[should_panic(expected = "must have a single id column")]
fn a_target_whose_primary_key_is_not_id_added_with_add_association_panics() {
    const BAD: BelongsToOf<DefaultRepo<coded_refs::Entity>, DefaultRepo<coded_targets::Entity>> =
        BelongsToOf::new("bad", coded_refs::Column::TargetKey);
    let mut r = common::registry();
    r.add(DefaultRepo::<coded_refs::Entity>::new())
        .conventions()
        .add_association(BAD);
    r.add(DefaultRepo::<coded_targets::Entity>::new())
        .conventions();
    r.verify();
}
