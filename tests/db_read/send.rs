//! The futures of the `Repo` operations are `Send`, so an application can await them in a spawned
//! task or in a handler of a multi-threaded server. Nothing is polled: the test is that this
//! compiles.

use crate::common::PlainDome;
use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::Dome;
use sea_orm::ColumnTrait;

use crate::common::context;
use crate::entities::{
    customer_billings, customers, master_tags, order_items, orders, setting_order_tags,
};
use crate::support::user;

type Billings = PlainDome<customer_billings::Entity>;
type Items = PlainDome<order_items::Entity>;
type OrderTags = PlainDome<setting_order_tags::Entity>;
type Tags = PlainDome<master_tags::Entity>;

struct Customers;

impl Customers {
    const BILLING: HasOneOf<Self, Billings> =
        HasOneOf::new("billing", customer_billings::Column::CustomerId);
}

impl Dome for Customers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();
}

struct Orders;

impl Orders {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();
}

fn assert_send<T: Send>(_: T) {}

#[test]
fn the_futures_of_repo_operations_are_send() {
    let ctx = context(user(&[]));
    let orders = ctx.repo::<Orders>();
    assert_send(orders.get(1));
    assert_send(orders.get_detail(1));
    assert_send(orders.find().all());
    assert_send(orders.find().count());
    assert_send(orders.patch(None, &Default::default()));
    assert_send(orders.insert(Default::default()));
    assert_send(orders.update(1, Default::default()));
    assert_send(orders.update_if(1, Default::default(), orders::Column::Id.eq(1)));
    assert_send(orders.touch(1));
    assert_send(ctx.begin_immediate());
    assert_send(orders.delete(1));
    assert_send(orders.purge(1));
    assert_send(orders.to_json(&[]));

    let items = orders.has_many(Orders::ITEMS, 1);
    assert_send(items.insert(Default::default()));
    assert_send(items.update(1, Default::default()));
    assert_send(items.delete(1));
    assert_send(items.delete_all());
    assert_send(items.nullify(1));

    let billing = ctx.repo::<Customers>().has_one(Customers::BILLING, 1);
    assert_send(billing.insert(Default::default()));
    assert_send(billing.update(Default::default()));
    assert_send(billing.delete());
    assert_send(billing.nullify());

    let tags = orders.belongs_to_many(Orders::TAGS, 1);
    assert_send(tags.attach(vec![1]));
    assert_send(tags.detach(vec![1]));
    assert_send(tags.detach_all());
    assert_send(tags.sync(vec![1]));
    assert_send(tags.attach_with(vec![(1, Default::default())]));
    assert_send(tags.sync_with(vec![(1, Default::default())]));
    assert_send(tags.update_join(1, Default::default()));

    let customer = orders.belongs_to(Orders::CUSTOMER, 1);
    assert_send(customer.select(1));
    assert_send(customer.clear());
}
