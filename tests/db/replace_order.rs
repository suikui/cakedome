//! A hasMany `Replace` removes the children that were not sent before it saves the sent ones, so a
//! sent child can take over a unique value of a removed one.

use cakedome::Context;
use cakedome::association::HasManyOf;
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::patch::Patching;
use cakedome::policy::{EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig, SaveStrategy};
use cakedome::repo::{Repo, RepoError};
use cakedome::validate::ValidationInput;
use chrono::SecondsFormat;
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait,
    QueryFilter, QueryOrder,
};
use serde_json::{Value, json};

use crate::common::registry;
use crate::entities::{customer_notes, customers};
use crate::support::{Log, context, db, identity, insert_customer, past, raw_customer};

/// Logs its hooks; the ones that run after a write also log the bodies of the customer's notes.
/// Refuses the body "bad", and to remove the note "pinned".
struct Notes {
    log: Log,
    on_removal: Option<customer_notes::ActiveModel>,
}

impl Notes {
    async fn change_sibling(&self, ctx: &Context) -> Result<(), RepoError> {
        if let Some(change) = &self.on_removal {
            change.clone().update(&ctx.conn()).await?;
        }
        Ok(())
    }

    async fn push_with_notes(
        &self,
        ctx: &Context,
        entry: String,
        customer_id: Option<i64>,
    ) -> Result<(), RepoError> {
        let bodies: Vec<String> = customer_notes::Entity::find()
            .filter(customer_notes::Column::CustomerId.eq(customer_id))
            .order_by_asc(customer_notes::Column::Body)
            .all(&ctx.conn())
            .await?
            .into_iter()
            .map(|n| n.body)
            .collect();
        self.log.push(format!("{entry}[{}]", bodies.join(",")));
        Ok(())
    }
}

#[async_trait]
impl Repo for Notes {
    type Entity = customer_notes::Entity;

    fn validate(
        &self,
        input: &ValidationInput<'_, customer_notes::Entity>,
        errors: &mut FieldErrors,
    ) {
        if matches!(&input.after.body, Set(body) if body == "bad") {
            errors.add("body", "bad", "bad");
        }
        let detaching = matches!(input.after.customer_id, Set(None));
        if detaching && input.before.is_some_and(|b| b.body == "pinned") {
            errors.add("body", "pinned", "pinned");
        }
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut customer_notes::ActiveModel,
        mode: WriteMode,
        before: Option<&customer_notes::Model>,
    ) -> Result<(), RepoError> {
        let body = match (&am.body, before) {
            (Set(body), _) => body.clone(),
            (_, Some(b)) => b.body.clone(),
            _ => String::new(),
        };
        self.log.push(if matches!(am.customer_id, Set(None)) {
            format!("before_detach:{body}")
        } else {
            format!("before_save:{mode:?}:{body}")
        });
        Ok(())
    }

    async fn after_save(
        &self,
        ctx: &Context,
        model: &customer_notes::Model,
        mode: WriteMode,
        before: Option<&customer_notes::Model>,
    ) -> Result<(), RepoError> {
        let (entry, customer_id) = match model.customer_id {
            None => {
                self.change_sibling(ctx).await?;
                (
                    format!("after_detach:{}", model.body),
                    before.and_then(|b| b.customer_id),
                )
            }
            id => (format!("after_save:{mode:?}:{}", model.body), id),
        };
        self.push_with_notes(ctx, entry, customer_id).await
    }

    async fn before_delete(
        &self,
        _ctx: &Context,
        model: &customer_notes::Model,
    ) -> Result<(), RepoError> {
        self.log.push(format!("before_delete:{}", model.body));
        Ok(())
    }

    async fn after_delete(
        &self,
        ctx: &Context,
        model: &customer_notes::Model,
    ) -> Result<(), RepoError> {
        self.change_sibling(ctx).await?;
        self.push_with_notes(
            ctx,
            format!("after_delete:{}", model.body),
            model.customer_id,
        )
        .await
    }
}

impl TablePolicy for Notes {}

#[async_trait]
impl EntityPolicy for Notes {
    async fn can_delete(
        &self,
        _ctx: &Context,
        model: &customer_notes::Model,
    ) -> Result<bool, RepoError> {
        Ok(model.body != "pinned")
    }
}

struct Customers;

type NotesOf = HasManyOf<Customers, Notes>;

impl Customers {
    const OWNED: NotesOf = HasManyOf::new("owned", customer_notes::Column::CustomerId)
        .save(SaveStrategy::Replace)
        .dependent(true);
    const LOOSE: NotesOf =
        HasManyOf::new("loose", customer_notes::Column::CustomerId).save(SaveStrategy::Replace);
    const VISIBLE: NotesOf = HasManyOf::new("visible", customer_notes::Column::CustomerId)
        .save(SaveStrategy::Replace)
        .filter(|| Condition::all().add(customer_notes::Column::Body.ne("hidden")));
    const OWNED_IN_BULK: NotesOf =
        HasManyOf::new("owned_in_bulk", customer_notes::Column::CustomerId)
            .save(SaveStrategy::Replace)
            .dependent(true)
            .cascade_callbacks(false);
    const LOOSE_IN_BULK: NotesOf =
        HasManyOf::new("loose_in_bulk", customer_notes::Column::CustomerId)
            .save(SaveStrategy::Replace)
            .cascade_callbacks(false);
    const MARKED: NotesOf = HasManyOf::new("marked", customer_notes::Column::CustomerId)
        .save(SaveStrategy::AppendWithDelete)
        .dependent(true);
}

impl Repo for Customers {
    type Entity = customers::Entity;

    fn initialize(e: RepoConfig<'_, customers::Entity>) -> RepoConfig<'_, customers::Entity> {
        e.association(Self::OWNED)
            .association(Self::LOOSE)
            .association(Self::VISIBLE)
            .association(Self::OWNED_IN_BULK)
            .association(Self::LOOSE_IN_BULK)
            .association(Self::MARKED)
    }
}

impl TablePolicy for Customers {}
impl EntityPolicy for Customers {}

struct Observed {
    log: Log,
}

#[async_trait]
impl ChangeObserver for Observed {
    fn name(&self) -> &'static str {
        "observed"
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        self.log
            .push(format!("observe:{}:{}", change.table, change.kind.as_str()));
        Ok(())
    }
}

/// A `Replace` association, its name, and whether it deletes the removed notes (otherwise their
/// foreign key becomes NULL).
const REPLACING: [(&str, NotesOf, bool); 4] = [
    ("owned", Customers::OWNED, true),
    ("loose", Customers::LOOSE, false),
    ("owned_in_bulk", Customers::OWNED_IN_BULK, true),
    ("loose_in_bulk", Customers::LOOSE_IN_BULK, false),
];

/// A DB where a customer cannot have two notes with the same body.
async fn unique_notes_db() -> DatabaseConnection {
    let db = db().await;
    db.execute_unprepared(
        "CREATE UNIQUE INDEX uq_customer_notes_body ON customer_notes (customer_id, body)",
    )
    .await
    .unwrap();
    db
}

fn notes_context(db: &DatabaseConnection) -> (Context, Log) {
    notes_context_with_removal(db, None)
}

fn notes_context_with_removal(
    db: &DatabaseConnection,
    on_removal: Option<customer_notes::ActiveModel>,
) -> (Context, Log) {
    let log = Log::default();
    let mut r: Registry = registry();
    r.add(Notes {
        log: log.clone(),
        on_removal,
    });
    r.add(Customers);
    r.observe(Observed { log: log.clone() });
    r.verify();
    let all = identity(&["entity.customers.*", "entity.customer_notes.*"]);
    (context(db, all, r), log)
}

/// Records the writes to the notes by contexts made after this call.
fn record_note_writes(db: &mut DatabaseConnection) -> Log {
    let writes = Log::default();
    let seen = writes.clone();
    db.set_metric_callback(move |info| {
        let sql = &info.statement.sql;
        if !sql.starts_with("SELECT") && sql.contains("customer_notes") {
            seen.push(sql.clone());
        }
    });
    writes
}

async fn insert_note(
    db: &DatabaseConnection,
    customer_id: i64,
    body: &str,
) -> customer_notes::Model {
    customer_notes::ActiveModel {
        customer_id: Set(Some(customer_id)),
        body: Set(body.to_string()),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

/// A new customer with one note per body.
async fn customer_with_notes(
    db: &DatabaseConnection,
    bodies: &[&str],
) -> (customers::Model, Vec<customer_notes::Model>) {
    let customer = insert_customer(db, "c", true).await;
    let mut notes = Vec::new();
    for body in bodies {
        notes.push(insert_note(db, customer.id, body).await);
    }
    (customer, notes)
}

fn new_note(body: &str) -> customer_notes::ActiveModel {
    customer_notes::ActiveModel {
        body: Set(body.to_string()),
        ..Default::default()
    }
}

fn edited_note(id: i64, body: &str) -> customer_notes::ActiveModel {
    customer_notes::ActiveModel {
        id: Unchanged(id),
        body: Set(body.to_string()),
        ..Default::default()
    }
}

fn renamed_customer(id: i64) -> customers::ActiveModel {
    customers::ActiveModel {
        id: Unchanged(id),
        name: Set("c2".to_string()),
        ..Default::default()
    }
}

async fn all_notes(db: &DatabaseConnection) -> Vec<customer_notes::Model> {
    customer_notes::Entity::find()
        .order_by_asc(customer_notes::Column::Id)
        .all(db)
        .await
        .unwrap()
}

async fn notes_of(db: &DatabaseConnection, customer_id: i64) -> Vec<(i64, String)> {
    customer_notes::Entity::find()
        .filter(customer_notes::Column::CustomerId.eq(customer_id))
        .order_by_asc(customer_notes::Column::Body)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|n| (n.id, n.body))
        .collect()
}

/// Asserts that `note` was deleted, or is kept without a customer.
async fn assert_removed(
    db: &DatabaseConnection,
    note: &customer_notes::Model,
    deleted: bool,
    case: &str,
) {
    let row = customer_notes::Entity::find_by_id(note.id)
        .one(db)
        .await
        .unwrap();
    let customer_id = row.map(|n| n.customer_id);
    assert_eq!(
        customer_id,
        if deleted { None } else { Some(None) },
        "{case}"
    );
}

fn validation_codes(res: Result<impl std::fmt::Debug, RepoError>) -> Vec<(String, &'static str)> {
    match res {
        Err(RepoError::Validation(errors)) => errors
            .0
            .iter()
            .flat_map(|(k, v)| v.iter().map(move |e| (k.clone(), e.code)))
            .collect(),
        other => panic!("expected Validation: {other:?}"),
    }
}

async fn patch(
    ctx: &Context,
    customer: &customers::Model,
    data: Value,
) -> Result<customers::Model, cakedome::patch::PatchError> {
    let repo = ctx.repo::<Customers>();
    let body = json!({
        "data": data,
        "modified": customer.modified.to_rfc3339_opts(SecondsFormat::Micros, true),
    });
    let patch = repo.patch(Some(customer.id), &body).await?;
    repo.save_patch(patch).await
}

#[tokio::test]
async fn a_new_child_takes_over_the_unique_value_of_a_removed_one() {
    let db = unique_notes_db().await;
    let (ctx, _) = notes_context(&db);
    let repo = ctx.repo::<Customers>();

    for (name, association, deletes) in REPLACING {
        for call in ["replace", "save_with", "save_patch"] {
            let case = format!("{name} {call}");
            let (c, notes) = customer_with_notes(&db, &["a", "b"]).await;
            let (kept, removed) = (&notes[0], &notes[1]);
            let rows = vec![edited_note(kept.id, "a"), new_note("b")];

            match call {
                "replace" => repo.replace(association, &c, rows).await.unwrap(),
                "save_with" => {
                    repo.save_with(renamed_customer(c.id))
                        .replace(association, rows)
                        .save()
                        .await
                        .unwrap();
                }
                _ => {
                    patch(
                        &ctx,
                        &c,
                        json!({name: [{"id": kept.id, "body": "a"}, {"body": "b"}]}),
                    )
                    .await
                    .unwrap();
                }
            }

            let after = notes_of(&db, c.id).await;
            assert_eq!(after.len(), 2, "{case}: {after:?}");
            assert_eq!(after[0], (kept.id, "a".to_string()), "{case}");
            assert_eq!(after[1].1, "b", "{case}");
            assert_ne!(after[1].0, removed.id, "{case}");
            assert_removed(&db, removed, deletes, &case).await;
        }
    }
}

#[tokio::test]
async fn a_kept_child_takes_over_the_unique_value_of_a_removed_one() {
    let db = unique_notes_db().await;
    let (ctx, _) = notes_context(&db);

    for (name, association, deletes) in REPLACING {
        let (c, notes) = customer_with_notes(&db, &["a", "b"]).await;

        ctx.repo::<Customers>()
            .replace(association, &c, vec![edited_note(notes[0].id, "b")])
            .await
            .unwrap();

        assert_eq!(
            notes_of(&db, c.id).await,
            [(notes[0].id, "b".to_string())],
            "{name}"
        );
        assert_removed(&db, &notes[1], deletes, name).await;
    }
}

#[tokio::test]
async fn the_hooks_of_a_removed_child_run_before_the_sent_rows_are_saved_in_order() {
    let db = unique_notes_db().await;
    let (ctx, log) = notes_context(&db);
    let saves = [
        "before_save:Add:b",
        "after_save:Add:b[a,b]",
        "observe:customer_notes:add",
        "before_save:Edit:a2",
        "after_save:Edit:a2[a2,b]",
        "observe:customer_notes:edit",
    ];

    for (association, removal) in [
        (
            Customers::OWNED,
            vec![
                "before_delete:b",
                "after_delete:b[a]",
                "observe:customer_notes:delete",
            ],
        ),
        (
            Customers::LOOSE,
            vec![
                "before_detach:b",
                "after_detach:b[a]",
                "observe:customer_notes:edit",
            ],
        ),
        (Customers::OWNED_IN_BULK, vec![]),
        (Customers::LOOSE_IN_BULK, vec![]),
    ] {
        let (c, notes) = customer_with_notes(&db, &["a", "b"]).await;

        ctx.repo::<Customers>()
            .replace(
                association,
                &c,
                vec![new_note("b"), edited_note(notes[0].id, "a2")],
            )
            .await
            .unwrap();

        let expected: Vec<&str> = removal.into_iter().chain(saves).collect();
        assert_eq!(log.take(), expected);
    }
}

#[tokio::test]
async fn a_refused_removal_saves_none_of_the_sent_rows() {
    let db = unique_notes_db().await;
    let (ctx, log) = notes_context(&db);
    let repo = ctx.repo::<Customers>();
    let (c, notes) = customer_with_notes(&db, &["a", "pinned"]).await;
    let before = all_notes(&db).await;
    let rows = || vec![edited_note(notes[0].id, "a2"), new_note("bad")];

    let delete = repo.replace(Customers::OWNED, &c, rows()).await;
    let detach = repo.replace(Customers::LOOSE, &c, rows()).await;

    assert!(matches!(delete, Err(RepoError::Forbidden)), "{delete:?}");
    assert_eq!(
        validation_codes(detach),
        [("loose.body".to_string(), "pinned")]
    );
    assert_eq!(log.take(), Vec::<String>::new());
    assert_eq!(all_notes(&db).await, before);
    assert_eq!(raw_customer(&db, c.id).await, Some(c));
}

#[tokio::test]
async fn replace_rechecks_ownership_after_a_delete_hook_moves_a_kept_child() {
    let db = unique_notes_db().await;
    let (c, notes) = customer_with_notes(&db, &["kept", "removed"]).await;
    let other = insert_customer(&db, "other", true).await;
    let before = all_notes(&db).await;
    let move_note = customer_notes::ActiveModel {
        id: Unchanged(notes[0].id),
        customer_id: Set(Some(other.id)),
        ..Default::default()
    };
    let (ctx, log) = notes_context_with_removal(&db, Some(move_note));

    let result = ctx
        .repo::<Customers>()
        .save_with(renamed_customer(c.id))
        .replace(
            Customers::OWNED,
            vec![new_note("new"), edited_note(notes[0].id, "edited")],
        )
        .save()
        .await;

    assert_eq!(
        validation_codes(result),
        [("owned.1.id".to_string(), "not_found")]
    );
    assert_eq!(
        log.take(),
        [
            "before_delete:removed",
            "after_delete:removed[]",
            "observe:customer_notes:delete"
        ]
    );
    assert_eq!(all_notes(&db).await, before);
    assert_eq!(raw_customer(&db, c.id).await, Some(c));
}

#[tokio::test]
async fn replace_rechecks_the_filter_after_a_detach_hook_hides_a_kept_child() {
    let db = unique_notes_db().await;
    let (c, notes) = customer_with_notes(&db, &["kept", "removed"]).await;
    let before = all_notes(&db).await;
    let (ctx, log) = notes_context_with_removal(&db, Some(edited_note(notes[0].id, "hidden")));

    let result = ctx
        .repo::<Customers>()
        .replace(
            Customers::VISIBLE,
            &c,
            vec![edited_note(notes[0].id, "edited")],
        )
        .await;

    assert_eq!(
        validation_codes(result),
        [("visible.0.id".to_string(), "not_found")]
    );
    assert_eq!(
        log.take(),
        [
            "before_detach:removed",
            "after_detach:removed[hidden]",
            "observe:customer_notes:edit"
        ]
    );
    assert_eq!(all_notes(&db).await, before);
    assert_eq!(raw_customer(&db, c.id).await, Some(c));
}

#[tokio::test]
async fn replace_rechecks_membership_without_undoing_a_hook_edit_on_an_unchanged_child() {
    let db = unique_notes_db().await;
    let (c, notes) = customer_with_notes(&db, &["kept", "removed"]).await;
    let (ctx, _) = notes_context_with_removal(&db, Some(edited_note(notes[0].id, "changed")));

    patch(
        &ctx,
        &c,
        json!({"owned": [{"id": notes[0].id, "body": "kept"}]}),
    )
    .await
    .unwrap();

    assert_eq!(
        notes_of(&db, c.id).await,
        [(notes[0].id, "changed".to_string())]
    );
}

#[tokio::test]
async fn a_failed_save_restores_the_removed_children_and_the_parent() {
    let db = unique_notes_db().await;
    let (ctx, _) = notes_context(&db);
    let repo = ctx.repo::<Customers>();

    for (name, association, _) in REPLACING {
        let (c, notes) = customer_with_notes(&db, &["a", "b"]).await;
        let before = all_notes(&db).await;
        let replace = |rows| {
            repo.save_with(renamed_customer(c.id))
                .replace(association, rows)
                .save()
        };

        let invalid = replace(vec![edited_note(notes[0].id, "a2"), new_note("bad")]).await;
        let duplicate = replace(vec![new_note("x"), new_note("x")]).await;

        assert_eq!(
            validation_codes(invalid),
            [(format!("{name}.1.body"), "bad")]
        );
        assert!(
            matches!(duplicate, Err(RepoError::Duplicate)),
            "{name}: {duplicate:?}"
        );
        assert_eq!(all_notes(&db).await, before, "{name}");
        assert_eq!(raw_customer(&db, c.id).await, Some(c), "{name}");
    }
}

#[tokio::test]
async fn an_id_that_is_not_a_current_child_is_an_error_before_any_child_is_written() {
    let mut db = unique_notes_db().await;
    let writes = record_note_writes(&mut db);
    let (ctx, log) = notes_context(&db);
    let (_, others) = customer_with_notes(&db, &["other"]).await;

    for (name, association, _) in REPLACING {
        let (c, notes) = customer_with_notes(&db, &["a", "b"]).await;
        let before = all_notes(&db).await;
        writes.take();

        let res = ctx
            .repo::<Customers>()
            .replace(
                association,
                &c,
                vec![
                    edited_note(notes[0].id, "a2"),
                    edited_note(others[0].id, "taken"),
                    new_note("bad"),
                    edited_note(i64::MAX, "missing"),
                ],
            )
            .await;

        assert_eq!(
            validation_codes(res),
            [
                (format!("{name}.1.id"), "not_found"),
                (format!("{name}.3.id"), "not_found"),
            ]
        );
        assert_eq!(log.take(), Vec::<String>::new(), "{name}");
        assert_eq!(writes.take(), Vec::<String>::new(), "{name}");
        assert_eq!(all_notes(&db).await, before, "{name}");
    }
}

#[tokio::test]
async fn resending_or_omitting_the_children_writes_none_and_an_empty_list_removes_them() {
    let mut db = unique_notes_db().await;
    let writes = record_note_writes(&mut db);
    let (ctx, log) = notes_context(&db);
    let (_, others) = customer_with_notes(&db, &["a"]).await;

    for (name, association, deletes) in REPLACING {
        let (c, notes) = customer_with_notes(&db, &["a", "b"]).await;
        let before = all_notes(&db).await;
        writes.take();

        ctx.repo::<Customers>()
            .replace(
                association,
                &c,
                notes
                    .iter()
                    .map(|n| edited_note(n.id, &n.body))
                    .collect::<Vec<_>>(),
            )
            .await
            .unwrap();
        let resent = raw_customer(&db, c.id).await;
        let renamed = patch(&ctx, &c, json!({"name": "c2"})).await.unwrap();

        assert_eq!(resent, Some(c.clone()), "{name}");
        assert_eq!(renamed.name, "c2", "{name}");
        assert_eq!(writes.take(), Vec::<String>::new(), "{name}");
        assert_eq!(all_notes(&db).await, before, "{name}");

        patch(&ctx, &renamed, json!({name: []})).await.unwrap();

        assert_eq!(notes_of(&db, c.id).await, [], "{name}");
        for note in &notes {
            assert_removed(&db, note, deletes, name).await;
        }
        assert_eq!(
            notes_of(&db, others[0].customer_id.unwrap()).await,
            [(others[0].id, "a".to_string())],
            "{name}"
        );
        log.take();
    }
}

#[tokio::test]
async fn append_with_delete_removes_the_marked_children_after_the_saves() {
    let db = unique_notes_db().await;
    let (ctx, log) = notes_context(&db);
    let (c, notes) = customer_with_notes(&db, &["a", "b"]).await;

    patch(
        &ctx,
        &c,
        json!({"marked": [{"id": notes[1].id, "_delete": true}, {"body": "c"}]}),
    )
    .await
    .unwrap();

    assert_eq!(
        log.take(),
        [
            "before_save:Add:c",
            "after_save:Add:c[a,b,c]",
            "observe:customer_notes:add",
            "before_delete:b",
            "after_delete:b[a,c]",
            "observe:customer_notes:delete",
        ]
    );
}
