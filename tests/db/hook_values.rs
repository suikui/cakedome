//! What `before_save` and `validate` see on an update: the whole row, with the columns that change
//! `Set` and the others `Unchanged` at their current value, whatever the caller passed.

use cakedome::Context;
use cakedome::association::HasManyOf;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::repo::RepoError;
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::{NotSet, Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, IntoActiveModel};

use crate::common::{Conventions, registry};
use crate::entities::{order_items, orders};
use crate::support::{Log, context, db, insert_customer, insert_tag, past, user};

/// `before_save` builds `name` from `tag_id` and `seq`. `validate` refuses seq 99 with that name.
struct Items(Log);

fn states(am: &order_items::ActiveModel) -> String {
    format!("tag_id={:?} seq={:?} name={:?}", am.tag_id, am.seq, am.name)
}

#[async_trait]
impl Dome for Items {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        t.conventions()
    }

    fn validate(&self, input: &ValidationInput<'_, order_items::Entity>, errors: &mut FieldErrors) {
        self.0.push(format!("validate: {}", states(input.after)));
        let (name, seq) = (&input.after.name, &input.after.seq);
        if let (Some(name), Some(99)) = (name.try_as_ref(), seq.try_as_ref()) {
            errors.add("seq", "refused", name);
        }
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut order_items::ActiveModel,
        _mode: WriteMode,
        _before: Option<&order_items::Model>,
    ) -> Result<(), RepoError> {
        self.0.push(format!("before_save: {}", states(am)));
        if let (Some(tag), Some(seq)) = (am.tag_id.try_as_ref(), am.seq.try_as_ref()) {
            am.name = Set(name_of(*tag, *seq));
        }
        Ok(())
    }
}

struct Orders;

impl Orders {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
}

#[async_trait]
impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions().association(Self::ITEMS)
    }
}

fn name_of(tag: Option<i64>, seq: i32) -> String {
    format!("{}-{seq}", tag.unwrap_or_default())
}

async fn setup(db: &DatabaseConnection) -> (Context, Log, order_items::Model) {
    let customer = insert_customer(db, "顧客", true).await;
    let order = orders::ActiveModel {
        customer_id: Set(customer.id),
        title: Set("注文".to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    let tag = insert_tag(db, "a", true).await;
    let item = order_items::ActiveModel {
        order_id: Set(order.id),
        name: Set(name_of(Some(tag.id), 1)),
        tag_id: Set(Some(tag.id)),
        seq: Set(1),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();

    let log = Log::default();
    let mut r = registry();
    r.add(Orders);
    r.add(Items(log.clone()));
    r.verify();
    (context(db, user(&["entity.*"]), r), log, item)
}

#[tokio::test]
async fn a_hook_computes_from_columns_that_keep_their_value() {
    let db = db().await;
    let (ctx, _, item) = setup(&db).await;
    let repo = ctx.repo::<Items>();
    let changes = |seq| order_items::ActiveModel {
        seq: Set(seq),
        ..Default::default()
    };
    let with_id = |seq| order_items::ActiveModel {
        id: Set(item.id),
        ..changes(seq)
    };

    let left_out = repo.update(item.id, changes(2)).await.unwrap();
    let same_value = repo
        .update(
            item.id,
            order_items::ActiveModel {
                tag_id: Set(item.tag_id),
                ..changes(3)
            },
        )
        .await
        .unwrap();
    let saved = repo.save(with_id(4)).await.unwrap();
    let conditional = repo
        .save_if(with_id(5), order_items::Column::Seq.eq(4))
        .await
        .unwrap();
    let child = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, item.order_id)
        .update(item.id, changes(6))
        .await
        .unwrap();

    let names = [left_out, same_value, saved, conditional, child].map(|row| row.name);
    assert_eq!(names, [2, 3, 4, 5, 6].map(|seq| name_of(item.tag_id, seq)));
}

#[tokio::test]
async fn a_model_read_earlier_does_not_bring_its_old_values_to_the_hook() {
    let db = db().await;
    let (ctx, _, old) = setup(&db).await;
    let repo = ctx.repo::<Items>();
    let tag = insert_tag(&db, "b", true).await;
    repo.update(
        old.id,
        order_items::ActiveModel {
            tag_id: Set(Some(tag.id)),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let mut am = old.into_active_model();
    am.seq = Set(2);
    let saved = repo.save(am).await.unwrap();

    assert_eq!(saved.tag_id, Some(tag.id));
    assert_eq!(saved.name, name_of(Some(tag.id), 2));
}

#[tokio::test]
async fn only_the_columns_that_change_are_set() {
    let db = db().await;
    let (ctx, log, item) = setup(&db).await;

    ctx.repo::<Items>()
        .update(
            item.id,
            order_items::ActiveModel {
                tag_id: Set(item.tag_id),
                name: NotSet,
                seq: Set(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let seen = |name| order_items::ActiveModel {
        tag_id: Unchanged(item.tag_id),
        seq: Set(2),
        name,
        ..Default::default()
    };
    assert_eq!(
        log.take(),
        [
            format!(
                "before_save: {}",
                states(&seen(Unchanged(item.name.clone())))
            ),
            format!("validate: {}", states(&seen(Set(name_of(item.tag_id, 2))))),
        ]
    );
}

#[tokio::test]
async fn validate_sees_a_value_that_does_not_change() {
    let db = db().await;
    let (ctx, _, item) = setup(&db).await;
    order_items::ActiveModel {
        id: Unchanged(item.id),
        seq: Set(99),
        ..Default::default()
    }
    .update(&*db)
    .await
    .unwrap();

    let res = ctx
        .repo::<Items>()
        .update(
            item.id,
            order_items::ActiveModel {
                tag_id: Set(None),
                ..Default::default()
            },
        )
        .await;

    let Err(RepoError::Validation(errors)) = res else {
        panic!("{res:?}");
    };
    assert!(errors.0.contains_key("seq"), "{errors:?}");
}
