//! Registration checks without a DB: binding key types, `DomeConfig`
//! settings.

mod common;

use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::common::Conventions;
use crate::common::PlainDome;
use crate::common::panic_message;

use cakedome::Context;
use cakedome::association::{
    BelongsToOf, FinderFuture, HasManyOf, HasOneOf, LoadQuery, ManyToManyOf, RelationInfo,
    SortOrder,
};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::registry::Registry;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition};
use serde_json::json;

mod lines {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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

mod accounts {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "accounts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub public_id: Uuid,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub username: String,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub nickname: String,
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
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "posts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub account_id: i64,
        pub author_key: Uuid,
        pub reviewer_no: i64,
        pub parent_id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub title: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod groups {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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

type Lines = PlainDome<lines::Entity>;
type Products = PlainDome<products::Entity>;
type Accounts = PlainDome<accounts::Entity>;
type Posts = PlainDome<posts::Entity>;
type Groups = PlainDome<groups::Entity>;
type AccountGroups = PlainDome<account_groups::Entity>;
type Comments = PlainDome<comments::Entity>;
type PostGroups = PlainDome<post_groups::Entity>;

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
    const PARENT: BelongsToOf<Posts, Posts> = BelongsToOf::new("parent", posts::Column::ParentId);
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
    posts: impl FnOnce(DomeConfig<'_, posts::Entity>),
    accounts: impl FnOnce(DomeConfig<'_, accounts::Entity>),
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

// ---- one target for each foreign key ----

/// Another entity on the table of `accounts`.
mod members {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "accounts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

struct Members;

#[async_trait]
impl Dome for Members {
    type Entity = members::Entity;

    crate::common::can_by_user!();

    fn dome_name() -> &'static str {
        "members"
    }
}

const REVIEWER: BelongsToOf<Posts, Accounts> =
    BelongsToOf::new("reviewer", posts::Column::ReviewerNo);

fn every_account(_ctx: &Context, q: LoadQuery<Accounts>) -> FinderFuture<'_, Accounts> {
    Box::pin(async move { Ok(q) })
}

fn every_comment(_ctx: &Context, q: LoadQuery<Comments>) -> FinderFuture<'_, Comments> {
    Box::pin(async move { Ok(q) })
}

/// `verify` refuses the registration and names the foreign key and, for both declarations, the
/// association and what it refers to.
fn assert_conflict(r: Registry, foreign_key: &str, declarations: [(&str, &str); 2]) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| r.verify()));
    let message = *result
        .expect_err("the registration is accepted")
        .downcast::<String>()
        .unwrap();
    let [first, second] = declarations;
    for part in [foreign_key, first.0, first.1, second.0, second.1] {
        assert!(message.contains(part), "{part} is not in: {message}");
    }
}

#[test]
fn two_belongs_to_of_one_column_with_different_targets_are_refused() {
    const PARENT: BelongsToOf<Posts, Posts> = BelongsToOf::new("parent", posts::Column::ReviewerNo);
    const BY_NO: BelongsToOf<Posts, Accounts, i64> =
        BelongsToOf::new("by_no", posts::Column::ReviewerNo)
            .binding_key(accounts::Column::EmployeeNo);
    const FOUND: BelongsToOf<Posts, Accounts, i64> =
        BelongsToOf::new("found", posts::Column::ReviewerNo)
            .binding_key(accounts::Column::EmployeeNo)
            .finder(every_account);
    let reviewer = ("posts.reviewer", "accounts.id");

    for r in [
        managed(
            |c| {
                c.association(REVIEWER).association(PARENT);
            },
            |_| {},
        ),
        managed(
            |c| {
                c.association(PARENT).association(REVIEWER);
            },
            |_| {},
        ),
    ] {
        assert_conflict(
            r,
            "posts.reviewer_no",
            [reviewer, ("posts.parent", "posts.id")],
        );
    }
    let r = managed(
        |c| {
            c.association(REVIEWER).association(BY_NO);
        },
        |_| {},
    );
    assert_conflict(
        r,
        "posts.reviewer_no",
        [reviewer, ("posts.by_no", "accounts.employee_no")],
    );
    let r = managed(
        |c| {
            c.association(REVIEWER).association(FOUND);
        },
        |_| {},
    );
    assert_conflict(
        r,
        "posts.reviewer_no",
        [reviewer, ("posts.found", "accounts.employee_no")],
    );
}

/// Two Domes of one table may let different users view a row.
#[test]
fn two_belongs_to_of_one_column_to_two_domes_of_a_table_are_refused() {
    const MEMBER: BelongsToOf<Posts, Members> =
        BelongsToOf::new("member", posts::Column::ReviewerNo);
    let mut r = managed(
        |c| {
            c.association(REVIEWER).association(MEMBER);
        },
        |_| {},
    );
    r.add(Members);
    assert_conflict(
        r,
        "posts.reviewer_no",
        [
            ("posts.reviewer", "accounts.id"),
            ("posts.member", "members.id"),
        ],
    );
}

#[test]
fn parents_that_write_one_foreign_key_with_different_targets_are_refused() {
    const WRITTEN: HasManyOf<Accounts, Comments> =
        HasManyOf::new("written", comments::Column::AccountId);
    const ODD: HasManyOf<Posts, Comments> = HasManyOf::new("odd", comments::Column::AccountId);
    const ODD_ONE: HasOneOf<Posts, Comments> =
        HasOneOf::new("odd_one", comments::Column::AccountId);
    const BY_NO: HasManyOf<Accounts, Comments, i64> =
        HasManyOf::new("by_no", comments::Column::AccountId)
            .binding_key(accounts::Column::EmployeeNo);
    let written = ("accounts.written", "accounts.id");

    let r = managed(
        |c| {
            c.association(ODD);
        },
        |c| {
            c.association(WRITTEN);
        },
    );
    assert_conflict(
        r,
        "comments.account_id",
        [written, ("posts.odd", "posts.id")],
    );
    let r = managed(
        |c| {
            c.association(ODD_ONE);
        },
        |c| {
            c.association(WRITTEN);
        },
    );
    assert_conflict(
        r,
        "comments.account_id",
        [written, ("posts.odd_one", "posts.id")],
    );
    let r = managed(
        |_| {},
        |c| {
            c.association(BY_NO).association(WRITTEN);
        },
    );
    assert_conflict(
        r,
        "comments.account_id",
        [written, ("accounts.by_no", "accounts.employee_no")],
    );
}

#[test]
fn a_belongs_to_that_differs_from_the_declaration_of_the_parent_is_refused() {
    const PARENT: BelongsToOf<Posts, Posts> = BelongsToOf::new("parent", posts::Column::AccountId);
    let r = managed(
        |c| {
            c.association(PARENT);
        },
        |c| {
            c.association(POSTS);
        },
    );
    assert_conflict(
        r,
        "posts.account_id",
        [
            ("posts.parent", "posts.id"),
            ("accounts.posts", "accounts.id"),
        ],
    );
}

#[test]
fn both_foreign_keys_of_a_join_table_are_compared() {
    const OTHER_PARENT: ManyToManyOf<Accounts, PostGroups, Groups> = ManyToManyOf::new(
        "other_parent",
        post_groups::Column::PostId,
        post_groups::Column::GroupId,
    );
    const OTHER_TARGET: ManyToManyOf<Posts, PostGroups, Accounts> = ManyToManyOf::new(
        "other_target",
        post_groups::Column::PostId,
        post_groups::Column::GroupId,
    );
    const JOIN_ROWS: HasManyOf<Accounts, PostGroups> =
        HasManyOf::new("join_rows", post_groups::Column::GroupId);

    let r = managed(
        |c| {
            c.association(POST_GROUPS);
        },
        |c| {
            c.association(OTHER_PARENT);
        },
    );
    assert_conflict(
        r,
        "post_groups.post_id",
        [
            ("posts.groups", "posts.id"),
            ("accounts.other_parent", "accounts.id"),
        ],
    );
    let r = managed(
        |c| {
            c.association(POST_GROUPS).association(OTHER_TARGET);
        },
        |_| {},
    );
    assert_conflict(
        r,
        "post_groups.group_id",
        [
            ("posts.groups", "groups.id"),
            ("posts.other_target", "accounts.id"),
        ],
    );
    let r = managed(
        |c| {
            c.association(POST_GROUPS);
        },
        |c| {
            c.association(JOIN_ROWS);
        },
    );
    assert_conflict(
        r,
        "post_groups.group_id",
        [
            ("posts.groups", "groups.id"),
            ("accounts.join_rows", "accounts.id"),
        ],
    );
}

/// A declaration of a parent with a condition only reads.
#[test]
fn parents_with_a_condition_may_share_a_foreign_key() {
    const WRITTEN: HasManyOf<Accounts, Comments> =
        HasManyOf::new("written", comments::Column::AccountId);
    const FILTERED: HasManyOf<Posts, Comments> =
        HasManyOf::new("filtered", comments::Column::AccountId).filter(some_comments);
    const FOUND: HasOneOf<Posts, Comments> =
        HasOneOf::new("found", comments::Column::AccountId).finder(every_comment);
    const LINKED: ManyToManyOf<Accounts, PostGroups, Accounts> = ManyToManyOf::new(
        "linked",
        post_groups::Column::PostId,
        post_groups::Column::GroupId,
    )
    .finder(every_account);
    managed(
        |c| {
            c.association(POST_GROUPS)
                .association(FILTERED)
                .association(FOUND);
        },
        |c| {
            c.association(WRITTEN).association(LINKED);
        },
    )
    .verify();
}

#[test]
fn declarations_of_one_target_agree_however_they_are_written() {
    const BY_ID: BelongsToOf<Posts, Accounts, i64> =
        BelongsToOf::new("by_id", posts::Column::AccountId).binding_key(accounts::Column::Id);
    const POSTS_BY_ID: HasManyOf<Accounts, Posts, i64> =
        HasManyOf::new("posts_by_id", posts::Column::AccountId).binding_key(accounts::Column::Id);
    const GROUPS_BY_ID: ManyToManyOf<Posts, PostGroups, Groups, i64, i64> = ManyToManyOf::new(
        "groups_by_id",
        post_groups::Column::PostId,
        post_groups::Column::GroupId,
    )
    .binding_key(posts::Column::Id)
    .target_binding_key(groups::Column::Id);
    // The other Dome of the table; only the belongsTo of one Dome must name the same Dome.
    const MEMBER_POSTS: HasManyOf<Members, Posts> =
        HasManyOf::new("posts", posts::Column::AccountId);
    let mut r = managed(
        |c| {
            c.association(AUTHOR)
                .association(BY_ID)
                .association(POST_GROUPS)
                .association(GROUPS_BY_ID);
        },
        |c| {
            c.association(POSTS).association(POSTS_BY_ID);
        },
    );
    r.add(Members).association(MEMBER_POSTS);
    r.verify();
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
    expected = "bindingKey column accounts.is_admin has type Boolean, which is not usable as a key"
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
    expected = "bindingKey column accounts.joined_at has type TimestampWithTimeZone, which is not usable as a key"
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

/// Also for an association that is only read, by its `finder`.
#[test]
fn many_to_many_with_one_join_column_for_both_keys_panics() {
    const LINKED: ManyToManyOf<Accounts, PostGroups, Accounts> = ManyToManyOf::new(
        "linked",
        post_groups::Column::GroupId,
        post_groups::Column::GroupId,
    );
    for linked in [LINKED, LINKED.finder(every_account)] {
        let r = managed(
            |_| {},
            |c| {
                c.association(linked);
            },
        );

        let message = panic_message(|| r.verify());

        assert_eq!(
            message,
            "accounts.linked: post_groups.group_id is the foreign key of both sides; name two columns of the join table"
        );
    }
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
        accounts::Column::Nickname,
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
    expected = "bindingKey column products.memo has type Text, which is not usable as a key (big_integer, integer, big_unsigned, unsigned, uuid, string)"
)]
fn a_text_binding_key_is_rejected() {
    const BAD: BelongsToOf<Lines, Products, String> =
        BelongsToOf::new("bad", lines::Column::Name).binding_key(products::Column::Memo);
    let mut r = common::registry();
    r.add(Products::new()).conventions();
    r.add(Lines::new()).conventions().association(BAD);
    r.verify();
}

// ---- unregistered Domes with the name of a registered one ----

mod other_accounts {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "accounts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod other_post_groups {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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

#[test]
#[should_panic(expected = "other_accounts::Entity> is not registered")]
fn an_unregistered_target_is_not_replaced_by_a_dome_of_the_same_name() {
    const AUTHOR: BelongsToOf<Posts, PlainDome<other_accounts::Entity>> =
        BelongsToOf::new("author", posts::Column::AccountId);
    let mut r = common::registry();
    r.add(Accounts::new()).conventions();
    r.add(Posts::new()).conventions().association(AUTHOR);
    r.verify();
}

#[test]
#[should_panic(expected = "other_post_groups::Entity> is not registered")]
fn an_unregistered_join_table_is_not_replaced_by_a_dome_of_the_same_name() {
    const GROUPS: ManyToManyOf<Posts, PlainDome<other_post_groups::Entity>, Groups> =
        ManyToManyOf::new(
            "groups",
            other_post_groups::Column::PostId,
            other_post_groups::Column::GroupId,
        );
    let mut r = common::registry();
    r.add(Groups::new()).conventions();
    r.add(PostGroups::new()).conventions();
    r.add(Posts::new()).conventions().association(GROUPS);
    r.verify();
}

// ---- DomeConfig settings ----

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

// ---- the Dome types of a declaration ----

mod coded_targets {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "coded_targets")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub key: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// The key type does not match the two key columns, which an Entity written by hand can get wrong.
mod two_keys {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Copy, Clone, Default, Debug, DeriveEntity)]
    pub struct Entity;

    impl EntityName for Entity {
        fn table_name(&self) -> &'static str {
            "two_keys"
        }
    }

    #[derive(
        Clone, Debug, PartialEq, Eq, DeriveModel, DeriveActiveModel, Serialize, Deserialize,
    )]
    pub struct Model {
        pub order_id: i64,
        pub tag_id: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveColumn)]
    pub enum Column {
        OrderId,
        TagId,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DerivePrimaryKey)]
    pub enum PrimaryKey {
        OrderId,
        TagId,
    }

    impl PrimaryKeyTrait for PrimaryKey {
        type ValueType = i64;

        fn auto_increment() -> bool {
            false
        }
    }

    impl ColumnTrait for Column {
        type EntityName = Entity;

        fn def(&self) -> ColumnDef {
            ColumnType::BigInteger.def()
        }
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod coded_refs {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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

macro_rules! other_dome {
    ($name:ident, $entity:ty) => {
        struct $name;
        impl cakedome::dome::Dome for $name {
            type Entity = $entity;

            crate::common::can_by_user!();
        }
    };
}

other_dome!(OtherPosts, posts::Entity);
other_dome!(OtherAccounts, accounts::Entity);
other_dome!(OtherAccountGroups, account_groups::Entity);
other_dome!(OtherGroups, groups::Entity);

#[test]
fn a_declaration_that_matches_the_registered_domes_passes_verify() {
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
    r.add(Accounts::new()).conventions().association(GROUPS_OK);
    r.add(Posts::new()).conventions().association(AUTHOR_OK);
    r.verify();
}

#[test]
#[should_panic(
    expected = "posts: association bad: own type registration::OtherPosts differs from the registered Dome type"
)]
fn belongs_to_with_another_own_type_panics() {
    const BAD: BelongsToOf<OtherPosts, Accounts> =
        BelongsToOf::new("bad", posts::Column::AccountId);
    let mut r = bound_registry(|_| {});
    r.add(Accounts::new()).conventions();
    r.add(Posts::new()).conventions().association(BAD);
    r.verify();
}

#[test]
#[should_panic(
    expected = "posts: association bad: target type registration::OtherAccounts differs from the registered Dome type"
)]
fn belongs_to_with_another_target_type_panics() {
    const BAD: BelongsToOf<Posts, OtherAccounts> =
        BelongsToOf::new("bad", posts::Column::AccountId);
    let mut r = bound_registry(|_| {});
    r.add(Accounts::new()).conventions();
    r.add(Posts::new()).conventions().association(BAD);
    r.verify();
}

#[test]
#[should_panic(
    expected = "accounts: association bad: join table type registration::OtherAccountGroups differs from the registered Dome type"
)]
fn many_to_many_with_another_join_table_type_panics() {
    const BAD: ManyToManyOf<Accounts, OtherAccountGroups, Groups> = ManyToManyOf::new(
        "bad",
        account_groups::Column::PublicId,
        account_groups::Column::GroupCode,
    );
    let mut r = bound_registry(|_| {});
    r.add(Accounts::new()).conventions().association(BAD);
    r.verify();
}

#[test]
#[should_panic(
    expected = "accounts: association bad: target type registration::OtherGroups differs from the registered Dome type"
)]
fn many_to_many_with_another_target_type_panics() {
    const BAD: ManyToManyOf<Accounts, AccountGroups, OtherGroups> = ManyToManyOf::new(
        "bad",
        account_groups::Column::PublicId,
        account_groups::Column::GroupCode,
    );
    let mut r = bound_registry(|_| {});
    r.add(Accounts::new()).conventions().association(BAD);
    r.verify();
}

#[test]
fn a_target_whose_primary_key_is_not_id_registers() {
    const BAD: BelongsToOf<PlainDome<coded_refs::Entity>, PlainDome<coded_targets::Entity>> =
        BelongsToOf::new("bad", coded_refs::Column::TargetKey);
    let mut r = common::registry();
    r.add(PlainDome::<coded_refs::Entity>::new())
        .conventions()
        .association(BAD);
    r.add(PlainDome::<coded_targets::Entity>::new())
        .conventions();
    r.verify();
}

#[test]
#[should_panic(expected = "two_keys: the primary key has 2 columns (order_id, tag_id)")]
fn a_primary_key_of_two_columns_with_the_type_of_one_panics() {
    let mut r = common::registry();
    r.add(PlainDome::<two_keys::Entity>::new()).conventions();
    r.verify();
}

#[test]
fn verify_reports_the_mistake_of_the_dome_registered_first() {
    for _ in 0..20 {
        let mut r = common::registry();
        r.add(Posts::new()).default(posts::Column::Id, json!(1));
        r.add(Accounts::new())
            .default(accounts::Column::Id, json!(1));
        r.add(PlainDome::<coded_refs::Entity>::new())
            .default(coded_refs::Column::Id, json!(1));
        let panic = catch_unwind(AssertUnwindSafe(|| r.verify())).unwrap_err();
        assert_eq!(
            panic.downcast_ref::<String>().unwrap(),
            "posts: column id is the primary key and takes no default"
        );
    }
}
