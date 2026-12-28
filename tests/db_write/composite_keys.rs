//! Primary keys of two columns through the DB: the texts of a post per language, which are
//! soft-deleted, and the join table of the posts and their tags.

use std::borrow::Borrow;
use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::key::{Key, KeyKind, RowId};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, DatabaseConnection, EntityTrait, IntoActiveModel, Order};
use serde_json::json;

use crate::common::columns;
use crate::support::{TestDb, create_table, db, system_context};

mod posts {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "ck_posts")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod tags {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "ck_tags")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod post_tags {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "ck_post_tags")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub post_id: i64,
        #[sea_orm(primary_key, auto_increment = false)]
        pub tag_id: i64,
        pub note: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// As `post_tags`, with a soft delete.
mod post_labels {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "ck_post_labels")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub post_id: i64,
        #[sea_orm(primary_key, auto_increment = false)]
        pub tag_id: i64,
        pub is_deleted: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod texts {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "ck_texts")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub post_id: i64,
        #[sea_orm(
            primary_key,
            auto_increment = false,
            column_type = "String(StringLen::N(10))"
        )]
        pub locale: String,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub body: String,
        pub is_deleted: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

struct Posts;

impl Posts {
    const TEXTS: HasManyOf<Self, Texts> = HasManyOf::new("texts", texts::Column::PostId);
    const TAGS: ManyToManyOf<Self, PostTags, Tags> =
        ManyToManyOf::new("tags", post_tags::Column::PostId, post_tags::Column::TagId);
    const LABELS: ManyToManyOf<Self, PostLabels, Tags> = ManyToManyOf::new(
        "labels",
        post_labels::Column::PostId,
        post_labels::Column::TagId,
    );
}

impl Dome for Posts {
    type Entity = posts::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, posts::Entity>) -> DomeConfig<'_, posts::Entity> {
        e.association(Self::TEXTS)
            .association(Self::TAGS)
            .association(Self::LABELS)
    }
}

struct Tags;

impl Dome for Tags {
    type Entity = tags::Entity;

    crate::common::can_by_user!();
}

struct PostTags;

impl PostTags {
    const POST: BelongsToOf<Self, Posts> = BelongsToOf::new("post", post_tags::Column::PostId);
    const TAG: BelongsToOf<Self, Tags> = BelongsToOf::new("tag", post_tags::Column::TagId);
}

impl Dome for PostTags {
    type Entity = post_tags::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, post_tags::Entity>) -> DomeConfig<'_, post_tags::Entity> {
        e.association(Self::POST).association(Self::TAG)
    }
}

struct PostLabels;

impl Dome for PostLabels {
    type Entity = post_labels::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, post_labels::Entity>) -> DomeConfig<'_, post_labels::Entity> {
        e.soft_deleted_when_true(post_labels::Column::IsDeleted)
    }
}

struct Texts;

impl Texts {
    const POST: BelongsToOf<Self, Posts> = BelongsToOf::new("post", texts::Column::PostId);
    /// The tags of the post of a text, joined on one column of its key. It only reads: `Posts::TAGS`
    /// writes the same foreign key.
    const LINKS: HasManyOf<Self, PostTags, i64> =
        HasManyOf::new("links", post_tags::Column::PostId)
            .binding_key(texts::Column::PostId)
            .filter(Condition::all);
}

impl Dome for Texts {
    type Entity = texts::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, texts::Entity>) -> DomeConfig<'_, texts::Entity> {
        e.soft_deleted_when_true(texts::Column::IsDeleted)
            .association(Self::POST)
            .association(Self::LINKS)
    }
}

#[derive(Clone, Default)]
struct Ids(Arc<Mutex<Vec<(String, RowId)>>>);

#[async_trait]
impl ChangeObserver for Ids {
    fn name(&self) -> &'static str {
        "ids"
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        let kind = change.kind.as_str().to_string();
        self.0.lock().unwrap().push((kind, change.id.clone()));
        Ok(())
    }
}

/// The posts 1 to 3 and the tags 1 to 3.
async fn setup() -> (TestDb, Context, Ids) {
    let db = db().await;
    create_table(&db, posts::Entity).await;
    create_table(&db, tags::Entity).await;
    create_table(&db, post_tags::Entity).await;
    create_table(&db, post_labels::Entity).await;
    create_table(&db, texts::Entity).await;
    for id in 1..=3 {
        let post = posts::ActiveModel { id: Set(id) };
        posts::Entity::insert(post).exec(&*db).await.unwrap();
        let tag = tags::ActiveModel { id: Set(id) };
        tags::Entity::insert(tag).exec(&*db).await.unwrap();
    }
    let ids = Ids::default();
    let mut r = Registry::new();
    r.add(Posts);
    r.add(Tags);
    r.add(PostTags);
    r.add(PostLabels);
    r.add(Texts);
    r.observe(ids.clone());
    r.verify();
    let ctx = system_context(&db, r);
    (db, ctx, ids)
}

fn text(post_id: i64, locale: &str) -> texts::ActiveModel {
    texts::ActiveModel {
        post_id: Set(post_id),
        ..of_post(locale)
    }
}

fn of_post(locale: &str) -> texts::ActiveModel {
    texts::ActiveModel {
        locale: Set(locale.to_string()),
        ..body(locale)
    }
}

fn body(body: &str) -> texts::ActiveModel {
    texts::ActiveModel {
        body: Set(body.to_string()),
        ..Default::default()
    }
}

fn key(post_id: i64, locale: &str) -> Key<Texts> {
    (post_id, locale.to_string())
}

/// The key, the body and the flag of every row of the table.
async fn stored(db: &DatabaseConnection) -> Vec<(i64, String, String, bool)> {
    let rows = texts::Entity::find().all(db).await.unwrap();
    let mut rows: Vec<_> = rows
        .into_iter()
        .map(|row| (row.post_id, row.locale, row.body, row.is_deleted))
        .collect();
    rows.sort();
    rows
}

fn row(post_id: i64, locale: &str, body: &str) -> (i64, String, String, bool) {
    (post_id, locale.to_string(), body.to_string(), false)
}

fn keys<'a, R: Borrow<texts::Model> + 'a>(
    rows: impl IntoIterator<Item = &'a R>,
) -> Vec<(i64, &'a str)> {
    rows.into_iter()
        .map(|row| row.borrow())
        .map(|row| (row.post_id, row.locale.as_str()))
        .collect()
}

fn codes<T: std::fmt::Debug>(result: Result<T, RepoError>) -> Vec<(String, &'static str)> {
    match result {
        Err(RepoError::Validation(errors)) => errors
            .0
            .iter()
            .flat_map(|(key, errors)| errors.iter().map(|e| (key.clone(), e.code)))
            .collect(),
        other => panic!("expected Validation: {other:?}"),
    }
}

fn assert_managed<T: std::fmt::Debug>(result: Result<T, RepoError>, column: &str) {
    assert!(
        matches!(&result, Err(RepoError::ManagedColumn(c)) if c == column),
        "expected ManagedColumn({column}): {result:?}"
    );
}

#[tokio::test]
async fn a_row_is_read_and_written_by_its_whole_key() {
    let (db, ctx, ids) = setup().await;
    let repo = ctx.repo::<Texts>();
    for (post_id, locale) in [(1, "en"), (1, "ja"), (2, "ja")] {
        let added = repo.insert(text(post_id, locale)).await.unwrap();
        assert_eq!(keys([&added]), [(post_id, locale)]);
    }

    assert_eq!(repo.get(key(1, "ja")).await.unwrap().body, "ja");
    let updated = repo.update(key(1, "ja"), body("new")).await.unwrap();
    assert_eq!(keys([&updated]), [(1, "ja")]);
    let unchanged = texts::Column::Body.eq("new");
    let updated = repo.update_if(key(1, "ja"), body("newer"), unchanged).await;
    assert_eq!(updated.unwrap().body, "newer");
    repo.touch(key(1, "ja")).await.unwrap();
    assert_eq!(
        stored(&db).await,
        [
            row(1, "en", "en"),
            row(1, "ja", "newer"),
            row(2, "ja", "ja")
        ]
    );

    repo.delete(key(1, "ja")).await.unwrap();
    let missing = [
        repo.get(key(1, "ja")).await.map(drop),
        repo.update(key(1, "ja"), body("x")).await.map(drop),
        repo.delete(key(1, "ja")).await,
        repo.get(key(2, "en")).await.map(drop),
        repo.update(key(2, "en"), body("x")).await.map(drop),
        repo.delete(key(2, "en")).await,
        repo.restore(key(1, "en")).await.map(drop),
    ];
    for result in missing {
        assert!(matches!(result, Err(RepoError::NotFound)), "{result:?}");
    }
    let restored = repo.restore(key(1, "ja")).await.unwrap();
    assert_eq!(
        (restored.body.as_str(), restored.is_deleted),
        ("newer", false)
    );
    repo.purge(key(1, "ja")).await.unwrap();
    assert_eq!(stored(&db).await, [row(1, "en", "en"), row(2, "ja", "ja")]);

    let id = RowId::Composite(vec![RowId::Int(1), RowId::Str("ja".to_string())]);
    let of_text: Vec<String> = std::mem::take(&mut *ids.0.lock().unwrap())
        .into_iter()
        .filter(|(_, changed)| *changed == id)
        .map(|(kind, _)| kind)
        .collect();
    assert_eq!(
        of_text,
        ["add", "edit", "edit", "delete", "restore", "delete"]
    );
}

#[tokio::test]
async fn an_update_changes_no_column_of_the_key() {
    let (db, ctx, _) = setup().await;
    let repo = ctx.repo::<Texts>();
    repo.insert(text(1, "en")).await.unwrap();

    let moved = repo.update(key(1, "en"), text(2, "en")).await;
    assert_managed(moved, "post_id");
    let moved = repo.update(key(1, "en"), text(1, "ja")).await;
    assert_managed(moved, "locale");
    let moved = texts::ActiveModel {
        locale: Unchanged("ja".to_string()),
        ..body("x")
    };
    assert_managed(repo.update(key(1, "en"), moved).await, "locale");
    assert_eq!(stored(&db).await, [row(1, "en", "en")]);

    let same = texts::ActiveModel {
        post_id: Set(1),
        locale: Set("en".to_string()),
        ..body("same key")
    };
    repo.update(key(1, "en"), same).await.unwrap();
    assert_eq!(stored(&db).await, [row(1, "en", "same key")]);

    let link = post_tags::ActiveModel {
        post_id: Set(1),
        tag_id: Set(1),
        ..Default::default()
    };
    let links = ctx.repo::<PostTags>();
    links.insert(link).await.unwrap();
    let post = links.belongs_to(PostTags::POST, (1, 1));
    assert_eq!(post.select(1).await.unwrap().post_id, 1);
    assert_managed(post.select(2).await, "post_id");
}

#[tokio::test]
async fn an_insert_needs_every_column_of_a_key_that_is_not_taken() {
    let (db, ctx, _) = setup().await;
    let repo = ctx.repo::<Texts>();
    let required = |columns: &[&str]| -> Vec<(String, &'static str)> {
        let columns = columns.iter();
        columns.map(|c| (c.to_string(), "required")).collect()
    };
    assert_eq!(
        codes(repo.insert(of_post("en")).await),
        required(&["post_id"])
    );
    let no_locale = texts::ActiveModel {
        post_id: Set(1),
        ..body("x")
    };
    assert_eq!(codes(repo.insert(no_locale).await), required(&["locale"]));
    assert_eq!(
        codes(repo.insert(body("x")).await),
        required(&["locale", "post_id"])
    );

    repo.insert(text(1, "en")).await.unwrap();
    let taken = [("post_id".to_string(), "unique")];
    assert_eq!(codes(repo.insert(text(1, "en")).await), taken);
    repo.insert(text(1, "ja")).await.unwrap();
    repo.insert(text(2, "en")).await.unwrap();
    // The deleted row still has the key.
    repo.delete(key(1, "en")).await.unwrap();
    assert_eq!(codes(repo.insert(text(1, "en")).await), taken);
    repo.restore(key(1, "en")).await.unwrap();
    let refused = repo.insert(text(9, "en")).await;
    assert_eq!(codes(refused), [("post_id".to_string(), "invalid_ref")]);
    assert_eq!(stored(&db).await.len(), 3);
}

#[tokio::test]
async fn patch_takes_the_key_of_a_new_row_only() {
    let (_db, ctx, _) = setup().await;
    let repo = ctx.repo::<Texts>();
    let input = columns(json!({"post_id": 1, "locale": "en", "body": "a"}));
    let am = repo.patch(None, &input).await.unwrap();
    repo.insert(am).await.unwrap();

    let read_only = [
        ("locale".to_string(), "read_only"),
        ("post_id".to_string(), "read_only"),
    ];
    let refused = repo.patch(Some(key(1, "en")), &input).await;
    assert_eq!(codes(refused), read_only);
    let input = columns(json!({"body": "b"}));
    let am = repo.patch(Some(key(1, "en")), &input).await.unwrap();
    assert_eq!(am.locale, Set("en".to_string()));
    assert_eq!(repo.update(key(1, "en"), am).await.unwrap().body, "b");
}

#[tokio::test]
async fn rows_are_read_in_parts_in_the_order_of_the_whole_key() {
    let (_db, ctx, _) = setup().await;
    let repo = ctx.repo::<Texts>();
    let all = [
        (1, "en"),
        (1, "fr"),
        (1, "ja"),
        (2, "en"),
        (2, "ja"),
        (3, "en"),
    ];
    for index in [4, 0, 5, 2, 1, 3] {
        let (post_id, locale) = all[index];
        repo.insert(text(post_id, locale)).await.unwrap();
    }

    for size in [1, 2, 4, 6] {
        let mut chunks = repo.find().chunk_by_id(size).unwrap();
        let mut read = Vec::new();
        while let Some(page) = chunks.next_page().await.unwrap() {
            assert!(page.len() as u64 <= size);
            let page = page.into_iter().map(|row| row.into_model());
            read.extend(page.map(|row| (row.post_id, row.locale)));
        }
        let expected = all.map(|(post_id, locale)| key(post_id, locale));
        assert_eq!(read, expected, "{size}");
    }

    let mut chunks = repo.find().chunk_by_id(2).unwrap();
    let mut left = all.len();
    while let Some(page) = chunks.next_page().await.unwrap() {
        for row in &page {
            repo.delete((row.post_id, row.locale.clone()))
                .await
                .unwrap();
            left -= 1;
        }
    }
    assert_eq!(left, 0);
}

#[tokio::test]
async fn children_with_such_a_key_are_written_through_their_parent() {
    let (db, ctx, _) = setup().await;
    let posts = ctx.repo::<Posts>();
    let of_first = posts.has_many(Posts::TEXTS, 1);
    for locale in ["en", "ja"] {
        let added = of_first.insert(of_post(locale)).await.unwrap();
        assert_eq!(keys([&added]), [(1, locale)]);
    }
    let of_second = posts.has_many(Posts::TEXTS, 2);
    of_second.insert(text(2, "en")).await.unwrap();
    assert_managed(of_second.insert(text(1, "fr")).await, "post_id");

    let updated = of_first.update(key(1, "ja"), body("new")).await.unwrap();
    assert_eq!(updated.body, "new");
    let elsewhere = of_first.update(key(2, "en"), body("x")).await;
    assert!(
        matches!(elsewhere, Err(RepoError::NotFound)),
        "{elsewhere:?}"
    );
    of_first.delete(key(1, "en")).await.unwrap();
    let rows = posts.find().contain(Posts::TEXTS);
    let rows = rows.order_by(posts::Column::Id, Order::Asc);
    let rows = rows.all().await.unwrap();
    let read: Vec<_> = rows
        .iter()
        .map(|post| {
            keys(
                post.related(Posts::TEXTS)
                    .unwrap()
                    .iter()
                    .map(|t| t.model()),
            )
        })
        .collect();
    assert_eq!(read, [vec![(1, "ja")], vec![(2, "en")], vec![]]);

    of_first.delete_all().await.unwrap();
    let kept: Vec<_> = stored(&db).await.into_iter().filter(|row| !row.3).collect();
    assert_eq!(kept, [row(2, "en", "en")]);
}

async fn links(db: &DatabaseConnection) -> Vec<(i64, i64, Option<String>)> {
    let rows = post_tags::Entity::find().all(db).await.unwrap();
    let mut rows: Vec<_> = rows
        .into_iter()
        .map(|row| (row.post_id, row.tag_id, row.note))
        .collect();
    rows.sort();
    rows
}

#[tokio::test]
async fn a_join_table_with_the_two_foreign_keys_as_its_key() {
    let (db, ctx, _) = setup().await;
    let posts = ctx.repo::<Posts>();
    let tags = posts.belongs_to_many(Posts::TAGS, 1);
    tags.attach(vec![1, 2]).await.unwrap();
    let noted = post_tags::ActiveModel {
        note: Set(Some("first".to_string())),
        ..Default::default()
    };
    let updated = tags.update_join(1, noted.clone()).await.unwrap();
    assert_eq!((updated.post_id, updated.tag_id), (1, 1));
    let moved = post_tags::ActiveModel {
        tag_id: Set(3),
        ..noted
    };
    assert_managed(tags.update_join(1, moved).await, "tag_id");
    // The pairs that exist stay as they are.
    tags.attach(vec![1, 3]).await.unwrap();
    posts
        .belongs_to_many(Posts::TAGS, 2)
        .attach(vec![1])
        .await
        .unwrap();
    let first = Some("first".to_string());
    assert_eq!(
        links(&db).await,
        [
            (1, 1, first.clone()),
            (1, 2, None),
            (1, 3, None),
            (2, 1, None)
        ]
    );

    let rows = posts.find().contain(Posts::TAGS);
    let rows = rows.filter(posts::Column::Id.eq(1));
    let rows = rows.all().await.unwrap();
    let read = rows[0].related(Posts::TAGS).unwrap();
    let notes: Vec<_> = read
        .iter()
        .map(|tag| (tag.id, tag.join_data(Posts::TAGS).unwrap().note.clone()))
        .collect();
    assert_eq!(notes, [(1, first.clone()), (2, None), (3, None)]);

    tags.detach(vec![3]).await.unwrap();
    tags.sync(vec![1, 3]).await.unwrap();
    assert_eq!(
        links(&db).await,
        [(1, 1, first), (1, 3, None), (2, 1, None)]
    );
    tags.detach_all().await.unwrap();
    assert_eq!(links(&db).await, [(2, 1, None)]);

    let links = ctx.repo::<PostTags>();
    let read = links.find().contain(PostTags::POST).contain(PostTags::TAG);
    let read = read.all().await.unwrap();
    let post = read[0].related(PostTags::POST).unwrap().unwrap();
    let tag = read[0].related(PostTags::TAG).unwrap().unwrap();
    assert_eq!((post.id, tag.id), (2, 1));
}

#[tokio::test]
async fn a_soft_deleted_pair_is_linked_again_by_restoring_its_row() {
    let (_db, ctx, _) = setup().await;
    let posts = ctx.repo::<Posts>();
    let labels = posts.belongs_to_many(Posts::LABELS, 1);
    labels.attach(vec![1, 2]).await.unwrap();
    labels.detach(vec![2]).await.unwrap();

    match labels.attach(vec![2]).await {
        Err(RepoError::IndexedValidation { errors, .. }) => {
            let found: Vec<_> = errors
                .iter()
                .map(|e| (e.index, e.field.as_deref(), e.error.code))
                .collect();
            assert_eq!(found, [(0, Some("post_id"), "unique")]);
        }
        other => panic!("{other:?}"),
    }

    ctx.repo::<PostLabels>().restore((1, 2)).await.unwrap();
    let post = posts.find().filter(posts::Column::Id.eq(1));
    let post = post.contain(Posts::LABELS).first().await.unwrap().unwrap();
    let linked = post.related(Posts::LABELS).unwrap();
    let linked: Vec<i64> = linked.iter().map(|tag| tag.id).collect();
    assert_eq!(linked, [1, 2]);
    let json = posts.to_json_one(&post).await.unwrap();
    assert_eq!(
        json["labels"][1]["_joinData"],
        json!({"post_id": 1, "tag_id": 2, "is_deleted": false})
    );
}

#[tokio::test]
async fn rows_with_such_a_key_are_counted_and_narrowed_by_their_children() {
    let (_db, ctx, _) = setup().await;
    let texts = ctx.repo::<Texts>();
    for (post_id, locale) in [(1, "en"), (1, "ja"), (2, "en"), (3, "en")] {
        texts.insert(text(post_id, locale)).await.unwrap();
    }
    let posts = ctx.repo::<Posts>();
    for (post_id, tag_ids) in [(1, vec![1, 2]), (3, vec![3])] {
        let tags = posts.belongs_to_many(Posts::TAGS, post_id);
        tags.attach(tag_ids).await.unwrap();
    }

    let rows = texts
        .find()
        .with_count(Texts::LINKS)
        .with_exists(Texts::LINKS)
        .contain(Texts::LINKS)
        .all()
        .await
        .unwrap();
    let mut read: Vec<_> = rows
        .iter()
        .map(|row| {
            let links = row.related(Texts::LINKS).unwrap().len();
            let count = row.count(Texts::LINKS).unwrap();
            assert_eq!(row.exists(Texts::LINKS).unwrap(), count > 0);
            (row.post_id, row.locale.as_str(), count, links)
        })
        .collect();
    read.sort();
    assert_eq!(
        read,
        [
            (1, "en", 2, 2),
            (1, "ja", 2, 2),
            (2, "en", 0, 0),
            (3, "en", 1, 1)
        ]
    );

    let having = texts.find().has(Texts::LINKS).all().await.unwrap();
    let mut having = keys(&having);
    having.sort();
    assert_eq!(having, [(1, "en"), (1, "ja"), (3, "en")]);
    let without = texts.find().doesnt_have(Texts::LINKS).all().await.unwrap();
    assert_eq!(keys(&without), [(2, "en")]);
    let without = posts.find().doesnt_have(Posts::TAGS).all().await.unwrap();
    let without: Vec<i64> = without.iter().map(|post| post.id).collect();
    assert_eq!(without, [2]);
}

#[tokio::test]
async fn more_rows_than_fit_in_one_condition_are_counted() {
    let (db, ctx, _) = setup().await;
    let rows = (0..1_500).map(|n| texts::ActiveModel {
        is_deleted: Set(false),
        ..text(1 + n % 3, &format!("l{n:04}"))
    });
    let rows: Vec<_> = rows.collect();
    for rows in rows.chunks(500) {
        let insert = texts::Entity::insert_many(rows.to_vec());
        insert.exec_without_returning(&*db).await.unwrap();
    }
    let tags = ctx.repo::<Posts>().belongs_to_many(Posts::TAGS, 1);
    tags.attach(vec![1, 2]).await.unwrap();

    let texts = ctx.repo::<Texts>();
    let rows = texts.find().with_count(Texts::LINKS).all().await.unwrap();
    assert_eq!(rows.len(), 1_500);
    for row in &rows {
        let expected = if row.post_id == 1 { 2 } else { 0 };
        assert_eq!(row.count(Texts::LINKS).unwrap(), expected);
    }
}

#[tokio::test]
async fn the_schema_names_every_column_of_the_key() {
    let (_db, ctx, _) = setup().await;
    let schema = ctx.repo::<Texts>().schema().await.unwrap();
    assert_eq!(schema.entity.primary_key, ["post_id", "locale"]);
    assert_eq!(schema.entity.key, [KeyKind::BigInteger, KeyKind::String]);
    let field = |name: &str| schema.fields.iter().find(|f| f.name == name).unwrap();
    for name in ["post_id", "locale"] {
        let field = field(name);
        assert_eq!((field.insertable, field.updatable), (true, false), "{name}");
    }
}

#[tokio::test]
async fn a_row_that_was_read_is_saved_again_under_another_key() {
    let (db, ctx, _) = setup().await;
    let repo = ctx.repo::<Texts>();
    let read = repo.insert(text(1, "en")).await.unwrap();
    let copy = texts::ActiveModel {
        post_id: Set(2),
        ..read.into_active_model()
    };
    repo.insert(copy).await.unwrap();
    assert_eq!(stored(&db).await, [row(1, "en", "en"), row(2, "en", "en")]);
}

/// The texts, whose language is the one of the application unless the caller gives one.
struct NumberedTexts;

impl Dome for NumberedTexts {
    type Entity = texts::Entity;

    crate::common::can_by_user!();

    fn new_key(&self) -> Option<Key<Self>> {
        Some((9, "en".to_string()))
    }
}

#[tokio::test]
async fn new_key_fills_only_the_columns_left_out() {
    let db = db().await;
    create_table(&db, texts::Entity).await;
    let mut r = Registry::new();
    r.add(NumberedTexts);
    r.verify();
    let ctx = system_context(&db, r);
    let repo = ctx.repo::<NumberedTexts>();
    let of_german = texts::ActiveModel {
        is_deleted: Set(false),
        ..of_post("de")
    };
    let of_nothing = texts::ActiveModel {
        is_deleted: Set(false),
        ..body("en")
    };
    for am in [of_german, of_nothing.clone()] {
        repo.insert(am).await.unwrap();
    }
    assert_eq!(stored(&db).await, [row(9, "de", "de"), row(9, "en", "en")]);
    let taken = [("post_id".to_string(), "unique")];
    assert_eq!(codes(repo.insert(of_nothing).await), taken);
}
