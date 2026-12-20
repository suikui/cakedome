//! Every public read and write operation against every way a Dome can refuse it, in one table.
//!
//! Each row names an operation, what is denied and the expected outcome. One test runs all rows
//! and reports every row that differs.

use crate::common::Conventions;
use std::sync::atomic::{AtomicUsize, Ordering};

use cakedome::Context;
use cakedome::association::{HasManyOf, ManyToManyOf};
use cakedome::dome::{DefaultDome, Dome};
use cakedome::marshal::WriteMode;
use cakedome::patch::{PatchError, Patching};
use cakedome::policy::{Action, ColumnAccess};
use cakedome::repo::{Loaded, RepoError};
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection};
use serde_json::json;

use crate::common::registry;
use crate::entities::{master_tags, order_items, order_tag_links, orders};
use crate::support::{context, db, identity, insert_tag, past};

type Tags = DefaultDome<master_tags::Entity>;

/// What a case refuses.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Deny {
    None,
    Can(Action),
    Scope(Action),
    ColumnWrite,
    ColumnRead,
    EntityAdd,
    EntityEdit,
    EntityDelete,
    ChildCan(Action),
    JoinCan(Action),
}

impl Deny {
    fn can(self, own: Deny, action: Action) -> bool {
        self != own_with(own, action)
    }
}

fn own_with(kind: Deny, action: Action) -> Deny {
    match kind {
        Deny::Can(_) => Deny::Can(action),
        Deny::ChildCan(_) => Deny::ChildCan(action),
        Deny::JoinCan(_) => Deny::JoinCan(action),
        other => other,
    }
}

struct OrdersDome {
    deny: Deny,
    title: String,
}

impl OrdersDome {
    const ITEMS: HasManyOf<Self, ItemsDome> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, LinksDome, Tags> = ManyToManyOf::new(
        "tags",
        order_tag_links::Column::OrderId,
        order_tag_links::Column::TagId,
    );
}

#[async_trait]
impl Dome for OrdersDome {
    type Entity = orders::Entity;

    fn initialize(
        e: cakedome::dome::DomeConfig<'_, orders::Entity>,
    ) -> cakedome::dome::DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["items"]
    }

    async fn can(&self, _ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(self.deny.can(Deny::Can(action), action))
    }

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(if self.deny == Deny::Scope(action) {
            Condition::all().add(orders::Column::Title.ne(self.title.as_str()))
        } else {
            Condition::all()
        })
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        Ok(match self.deny {
            Deny::ColumnWrite => ColumnAccess::all().read_only(orders::Column::Title),
            Deny::ColumnRead => ColumnAccess::all().hide(orders::Column::Title),
            _ => ColumnAccess::all(),
        })
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut orders::ActiveModel,
        _mode: WriteMode,
        before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        let refused = match before {
            None => self.deny == Deny::EntityAdd,
            Some(_) => self.deny == Deny::EntityEdit,
        };
        if refused {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }

    async fn before_delete(&self, _ctx: &Context, _model: &orders::Model) -> Result<(), RepoError> {
        if self.deny == Deny::EntityDelete {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }
}

struct ItemsDome(Deny);

#[async_trait]
impl Dome for ItemsDome {
    type Entity = order_items::Entity;

    async fn can(&self, _ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(self.0.can(Deny::ChildCan(action), action))
    }
}

struct LinksDome(Deny);

#[async_trait]
impl Dome for LinksDome {
    type Entity = order_tag_links::Entity;

    async fn can(&self, _ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(self.0.can(Deny::JoinCan(action), action))
    }
}

#[derive(Clone, Copy, Debug)]
enum Op {
    FindAll,
    FindCount,
    Get,
    GetDetail,
    Contain,
    ContainDefault,
    Load,
    ToJsonOne,
    SaveAdd,
    SaveEdit,
    Update,
    Insert,
    SaveIf,
    Touch,
    Delete,
    Purge,
    EditWithChildren,
    InsertItem,
    DeleteItem,
    DeleteAllItems,
    AttachTags,
    DetachTags,
    SyncTags,
    DeleteWithChildren,
    PatchAdd,
    PatchEdit,
}

#[derive(Clone, Debug, PartialEq)]
enum Outcome {
    Ok,
    Empty,
    Forbidden,
    NotFound,
    Restricted,
    /// The association was not loaded (a read that drops an unusable association).
    Dropped,
    JsonWithTitle,
    JsonWithoutTitle,
    Invalid(String),
    Other(String),
}

fn failure(e: RepoError) -> Outcome {
    match e {
        RepoError::Forbidden => Outcome::Forbidden,
        RepoError::NotFound => Outcome::NotFound,
        RepoError::Restricted(_) => Outcome::Restricted,
        RepoError::Validation(errors) => invalid(&errors),
        other => Outcome::Other(format!("{other:?}")),
    }
}

fn invalid(errors: &cakedome::marshal::FieldErrors) -> Outcome {
    let codes: Vec<String> = errors
        .0
        .iter()
        .flat_map(|(k, v)| v.iter().map(move |e| format!("{k}:{}", e.code)))
        .collect();
    Outcome::Invalid(codes.join(","))
}

fn patch_failure(e: PatchError) -> Outcome {
    match e {
        PatchError::Repo(e) => failure(e),
        PatchError::Invalid(errors) => invalid(&errors),
        other => Outcome::Other(format!("{other:?}")),
    }
}

fn done<T>(r: Result<T, RepoError>) -> Outcome {
    r.map_or_else(failure, |_| Outcome::Ok)
}

fn patched<T>(r: Result<T, PatchError>) -> Outcome {
    r.map_or_else(patch_failure, |_| Outcome::Ok)
}

fn rows_outcome(n: usize) -> Outcome {
    if n == 0 { Outcome::Empty } else { Outcome::Ok }
}

/// Rows of one case. Titles are unique per case so that `scope` can hide exactly this order.
struct Seed {
    title: String,
    order: orders::Model,
    item: order_items::Model,
    tag_a: i64,
    tag_b: i64,
}

static CASES: AtomicUsize = AtomicUsize::new(0);

async fn seed(db: &DatabaseConnection) -> Seed {
    let n = CASES.fetch_add(1, Ordering::SeqCst);
    let title = format!("case{n}");
    let order = orders::ActiveModel {
        customer_id: Set(1),
        title: Set(title.clone()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    let item = order_items::ActiveModel {
        order_id: Set(order.id),
        name: Set("item".to_string()),
        seq: Set(0),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    let tag_a = insert_tag(db, &format!("{title}a"), true).await.id;
    let tag_b = insert_tag(db, &format!("{title}b"), true).await.id;
    order_tag_links::ActiveModel {
        order_id: Set(order.id),
        tag_id: Set(tag_a),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    Seed {
        title,
        order,
        item,
        tag_a,
        tag_b,
    }
}

fn new_item() -> order_items::ActiveModel {
    order_items::ActiveModel {
        name: Set("new item".to_string()),
        ..Default::default()
    }
}

async fn run(db: &DatabaseConnection, op: Op, deny: Deny) -> Outcome {
    let s = seed(db).await;
    let mut r = registry();
    r.add(OrdersDome {
        deny,
        title: s.title.clone(),
    });
    r.add(ItemsDome(deny)).conventions();
    r.add(LinksDome(deny)).conventions();
    r.add(Tags::new()).conventions();
    r.verify();
    let ctx = context(
        db,
        identity(&[
            "entity.orders.*",
            "entity.order_items.*",
            "entity.order_tag_links.*",
            "entity.master_tags.*",
        ]),
        r,
    );
    let repo = ctx.repo::<OrdersDome>();
    let id = s.order.id;
    let title = orders::Column::Title.eq(s.title.as_str());
    let add_am = || orders::ActiveModel {
        customer_id: Set(1),
        title: Set("added".to_string()),
        ..Default::default()
    };
    let edit_am = || orders::ActiveModel {
        id: Unchanged(id),
        title: Set("edited".to_string()),
        ..Default::default()
    };

    match op {
        Op::FindAll => repo
            .find()
            .filter(title)
            .all()
            .await
            .map_or_else(failure, |rows| rows_outcome(rows.len())),
        Op::FindCount => repo
            .find()
            .filter(title)
            .count()
            .await
            .map_or_else(failure, |n| rows_outcome(n as usize)),
        Op::Get => match repo.get(id).await {
            Ok(model) if model.title == s.title => Outcome::Ok,
            Ok(model) => Outcome::Other(format!("{model:?}")),
            Err(e) => failure(e),
        },
        Op::GetDetail => done(repo.get_detail(id).await),
        Op::Contain => match repo
            .find()
            .filter(title)
            .contain(OrdersDome::ITEMS)
            .all()
            .await
        {
            Err(e) => failure(e),
            Ok(rows) if rows.is_empty() => Outcome::Empty,
            Ok(rows) => match rows[0].related(OrdersDome::ITEMS) {
                Ok(items) if items.len() == 1 => Outcome::Ok,
                Ok(items) => Outcome::Other(format!("{} items", items.len())),
                Err(_) => Outcome::Dropped,
            },
        },
        Op::ContainDefault => match repo.find().filter(title).contain_default().all().await {
            Err(e) => failure(e),
            Ok(rows) if rows.is_empty() => Outcome::Empty,
            Ok(rows) => match rows[0].related(OrdersDome::ITEMS) {
                Ok(items) if items.len() == 1 => Outcome::Ok,
                Ok(items) => Outcome::Other(format!("{} items", items.len())),
                Err(_) => Outcome::Dropped,
            },
        },
        Op::Load => match repo
            .load(std::slice::from_ref(&s.order), OrdersDome::ITEMS)
            .await
        {
            Err(e) => failure(e),
            Ok(map) => rows_outcome(map.len()),
        },
        Op::ToJsonOne => match repo.to_json_one(&Loaded::from(s.order.clone())).await {
            Err(e) => failure(e),
            Ok(json) if json.get("title").is_some() => Outcome::JsonWithTitle,
            Ok(_) => Outcome::JsonWithoutTitle,
        },
        Op::SaveAdd => done(repo.save(add_am()).await),
        Op::Insert => done(repo.insert(add_am()).await),
        Op::SaveEdit => done(repo.save(edit_am()).await),
        Op::Update => done(repo.update(id, edit_am()).await),
        Op::SaveIf => done(
            repo.save_if(edit_am(), orders::Column::Modified.eq(s.order.modified))
                .await,
        ),
        Op::Touch => done(repo.touch(id).await),
        Op::Delete => done(repo.delete(id).await),
        Op::Purge => done(repo.purge(id).await),
        Op::EditWithChildren => {
            let edited = async {
                let tx = ctx.begin().await?;
                let in_tx = tx.repo::<OrdersDome>();
                in_tx
                    .update(
                        id,
                        orders::ActiveModel {
                            title: Set("edited".to_string()),
                            ..Default::default()
                        },
                    )
                    .await?;
                in_tx
                    .has_many(OrdersDome::ITEMS, id)
                    .insert(new_item())
                    .await?;
                tx.commit().await?;
                Ok::<(), RepoError>(())
            };
            done(edited.await)
        }
        Op::InsertItem => done(
            repo.has_many(OrdersDome::ITEMS, id)
                .insert(new_item())
                .await,
        ),
        Op::DeleteItem => done(repo.has_many(OrdersDome::ITEMS, id).delete(s.item.id).await),
        Op::DeleteAllItems => done(repo.has_many(OrdersDome::ITEMS, id).delete_all().await),
        Op::AttachTags => done(
            repo.belongs_to_many(OrdersDome::TAGS, id)
                .attach(vec![s.tag_b])
                .await,
        ),
        Op::DetachTags => done(
            repo.belongs_to_many(OrdersDome::TAGS, id)
                .detach(vec![s.tag_a])
                .await,
        ),
        Op::SyncTags => done(
            repo.belongs_to_many(OrdersDome::TAGS, id)
                .sync(vec![s.tag_b])
                .await,
        ),
        Op::DeleteWithChildren => {
            let deleted = async {
                let tx = ctx.begin().await?;
                let in_tx = tx.repo::<OrdersDome>();
                in_tx.has_many(OrdersDome::ITEMS, id).delete_all().await?;
                in_tx
                    .belongs_to_many(OrdersDome::TAGS, id)
                    .detach_all()
                    .await?;
                in_tx.delete(id).await?;
                tx.commit().await?;
                Ok::<(), RepoError>(())
            };
            done(deleted.await)
        }
        Op::PatchAdd => {
            let body = json!({"data": {"customer_id": 1, "title": "patched"}});
            match repo.patch(None, &body).await {
                Ok(patch) => patched(repo.save_patch(patch).await),
                Err(e) => patch_failure(e),
            }
        }
        Op::PatchEdit => {
            let body = json!({"data": {"title": "patched"}});
            match repo.patch(Some(id), &body).await {
                Ok(patch) => patched(repo.save_patch(patch).await),
                Err(e) => patch_failure(e),
            }
        }
    }
}

fn rows() -> Vec<(Op, Deny, Outcome)> {
    use Action::{Add, Edit, View};
    use Deny::{
        Can, ChildCan, ColumnRead, ColumnWrite, EntityAdd, EntityDelete, EntityEdit, JoinCan, Scope,
    };
    use Op::*;
    let mut t: Vec<(Op, Deny, Outcome)> = Vec::new();
    let mut row = |op, deny, outcome| t.push((op, deny, outcome));

    for op in [FindAll, FindCount, Get, GetDetail, Contain, ContainDefault] {
        row(op, Deny::None, Outcome::Ok);
        row(op, Can(View), Outcome::Forbidden);
        row(op, Can(Edit), Outcome::Ok);
        let hidden = match op {
            Get | GetDetail => Outcome::NotFound,
            _ => Outcome::Empty,
        };
        row(op, Scope(View), hidden);
        row(op, Scope(Edit), Outcome::Ok);
    }
    row(Get, ColumnRead, Outcome::Ok);
    row(Contain, ChildCan(View), Outcome::Forbidden);
    row(ContainDefault, ChildCan(View), Outcome::Dropped);
    row(GetDetail, ChildCan(View), Outcome::Ok);
    row(Load, Deny::None, Outcome::Ok);
    row(Load, ChildCan(View), Outcome::Forbidden);
    row(ToJsonOne, Deny::None, Outcome::JsonWithTitle);
    row(ToJsonOne, ColumnWrite, Outcome::JsonWithTitle);
    row(ToJsonOne, ColumnRead, Outcome::JsonWithoutTitle);

    for op in [SaveAdd, Insert, PatchAdd] {
        row(op, Deny::None, Outcome::Ok);
        row(op, Can(Add), Outcome::Forbidden);
        row(op, Can(Edit), Outcome::Ok);
        row(op, Scope(Add), Outcome::Ok);
        row(op, EntityAdd, Outcome::Forbidden);
        row(op, EntityEdit, Outcome::Ok);
    }
    for op in [SaveAdd, Insert] {
        row(op, ColumnWrite, Outcome::Forbidden);
        row(op, ColumnRead, Outcome::Forbidden);
    }
    row(
        PatchAdd,
        ColumnWrite,
        Outcome::Invalid("title:read_only".into()),
    );
    row(
        PatchAdd,
        ColumnRead,
        Outcome::Invalid("title:unknown".into()),
    );

    for op in [SaveEdit, Update, SaveIf, PatchEdit] {
        row(op, Deny::None, Outcome::Ok);
        row(op, Can(Edit), Outcome::Forbidden);
        row(op, Can(Add), Outcome::Ok);
        row(op, Scope(Edit), Outcome::NotFound);
        row(op, Scope(View), Outcome::Ok);
        row(op, EntityEdit, Outcome::Forbidden);
        row(op, EntityAdd, Outcome::Ok);
    }
    for op in [SaveEdit, Update, SaveIf] {
        row(op, ColumnWrite, Outcome::Forbidden);
        row(op, ColumnRead, Outcome::Forbidden);
    }
    row(
        PatchEdit,
        ColumnWrite,
        Outcome::Invalid("title:read_only".into()),
    );
    row(
        PatchEdit,
        ColumnRead,
        Outcome::Invalid("title:unknown".into()),
    );

    row(Touch, Deny::None, Outcome::Ok);
    row(Touch, Can(Edit), Outcome::Forbidden);
    row(Touch, Scope(Edit), Outcome::NotFound);
    row(Touch, ColumnWrite, Outcome::Ok);
    row(Touch, ColumnRead, Outcome::Ok);
    row(Touch, EntityEdit, Outcome::Ok);

    // The order still has its item and tag, which a plain delete or purge refuses only after the
    // Policy has passed.
    for (op, allowed) in [
        (Delete, Outcome::Restricted),
        (Purge, Outcome::Restricted),
        (DeleteWithChildren, Outcome::Ok),
    ] {
        row(op, Deny::None, allowed.clone());
        row(op, Can(Action::Delete), Outcome::Forbidden);
        row(op, Can(Edit), allowed.clone());
        row(op, Scope(Action::Delete), Outcome::NotFound);
        row(op, Scope(Edit), allowed.clone());
        row(op, EntityDelete, Outcome::Forbidden);
        row(op, EntityEdit, allowed);
    }
    // Releasing the children needs only the parent's View.
    row(DeleteWithChildren, Can(View), Outcome::Forbidden);
    row(DeleteWithChildren, Scope(View), Outcome::NotFound);
    row(
        DeleteWithChildren,
        ChildCan(Action::Delete),
        Outcome::Forbidden,
    );
    row(
        DeleteWithChildren,
        JoinCan(Action::Delete),
        Outcome::Forbidden,
    );

    // The children and join rows need the parent's View, but not its Edit or its `before_save`.
    for op in [
        InsertItem,
        DeleteItem,
        DeleteAllItems,
        AttachTags,
        DetachTags,
        SyncTags,
    ] {
        row(op, Deny::None, Outcome::Ok);
        row(op, Can(View), Outcome::Forbidden);
        row(op, Scope(View), Outcome::NotFound);
        row(op, Can(Edit), Outcome::Ok);
        row(op, Can(Action::Delete), Outcome::Ok);
        row(op, Scope(Edit), Outcome::Ok);
        row(op, EntityEdit, Outcome::Ok);
    }
    // The parent's own update needs its Edit; the item that follows needs its View.
    row(EditWithChildren, Deny::None, Outcome::Ok);
    row(EditWithChildren, Can(View), Outcome::Forbidden);
    row(EditWithChildren, Can(Edit), Outcome::Forbidden);
    row(EditWithChildren, Can(Action::Delete), Outcome::Ok);
    row(EditWithChildren, Scope(Edit), Outcome::NotFound);
    row(EditWithChildren, EntityEdit, Outcome::Forbidden);
    row(EditWithChildren, ChildCan(Add), Outcome::Forbidden);
    row(InsertItem, ChildCan(Add), Outcome::Forbidden);
    row(DeleteItem, ChildCan(Action::Delete), Outcome::Forbidden);
    row(DeleteAllItems, ChildCan(Action::Delete), Outcome::Forbidden);
    row(AttachTags, JoinCan(Add), Outcome::Forbidden);
    row(DetachTags, JoinCan(Action::Delete), Outcome::Forbidden);
    row(SyncTags, JoinCan(Add), Outcome::Forbidden);
    row(SyncTags, JoinCan(Action::Delete), Outcome::Forbidden);
    t
}

#[tokio::test]
async fn each_permission_method_and_hook_refuses_the_operations_it_covers() {
    let db = db().await;
    let mut wrong = Vec::new();

    for (op, deny, expected) in rows() {
        let actual = run(&db, op, deny).await;
        if actual != expected {
            wrong.push(format!(
                "{op:?} / {deny:?}: expected {expected:?}, got {actual:?}"
            ));
        }
    }

    assert!(
        wrong.is_empty(),
        "{} rows differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
