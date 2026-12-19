# cakedome の使い方

[English](guide.md)

アプリで cakedome を使う手順を、順に説明します。例では次の5つの表を使います。

| 表 | 列 | 種類 |
|---|---|---|
| `customers` | `id`・`name`・`email`・`is_active`・`created`・`modified` | 論理削除 |
| `orders` | `id`・`customer_id`・`title`・`is_active`・`created`・`modified` | 論理削除 |
| `order_items` | `id`・`order_id`・`name`・`seq`・`is_active`・`created`・`modified` | 論理削除、並び順あり |
| `master_tags` | `id`・`code`・`name`・`is_active` | マスタ（無効にするだけで、消さない） |
| `setting_order_tags` | `id`・`order_id`・`tag_id`・`seq` | 注文とタグの中間テーブル |

Entity は、ふつうの SeaORM の Entity（`DeriveEntityModel`。`Relation` は空）です。関連は、Entity ではなく Repo に宣言します。

1. [準備](#1-準備)
2. [テーブルの設定](#2-テーブルの設定)
3. [Repo](#3-repo)
4. [Policy](#4-policy)
5. [Registry と Context](#5-registry-と-context)
6. [読む](#6-読む)
7. [書く](#7-書く)
8. [リクエストの値を保存する](#8-リクエストの値を保存する)
9. [フックと observer](#9-フックと-observer)
10. [文言](#10-文言)
11. [Context に入れる値](#11-context-に入れる値)
12. [層を作る](#12-層を作る)

## 1. 準備

```toml
[dependencies]
cakedome = "0.1"
sea-orm = { version = "2.0", features = ["macros", "sqlx-mysql", "runtime-tokio-rustls"] }
```

アプリが使う DB ドライバーと非同期ランタイムを SeaORM の側で有効にしてください。SQLite で文字列キーを使う場合は、`Registry::verify_keys` が列の照合順序を読み取れるように、cakedome の `sqlite` feature も有効にします。よく使う部品は、次の2行で入ります。

```rust
use cakedome::prelude::*;
use sea_orm::entity::prelude::*;
```

## 2. テーブルの設定

cakedome は、表や列の名前から何も推測しません。各 Repo が、管理する列を `Repo::initialize` か、`Registry::add` が返す `RepoConfig` で指定します。何も指定しない表には管理する列が無く、`delete` は行を消します。

| 設定 | 意味 |
|---|---|
| `soft_delete(列)` | `delete` は Boolean のフラグを false にする。読むのはフラグが true の行だけ |
| `activatable(列)` | 行はフラグで無効にし、削除しない。無効な行も読む |
| `hard_delete()` | `delete` は行を消す（既定） |
| `created_column(列)`・`modified_column(列)` | 追加と更新で cakedome が入れる DateTime の列 |
| `order_column(列)` | 子と中間テーブルの行の並び順を持つ `i32` の列。`reorder` が書く |

`soft_delete`・`activatable`・`hard_delete` は最後の指定が勝ちます。管理する列もそれぞれ最後の指定が勝ち、`hard_delete` の前に指定したフラグはもう管理しません。列が役割に合わなければ、登録のときに panic します。フラグは Boolean、日時の列は DateTime、並び順の列は `Integer` です。

共通の決まりは関数にして、各 Repo の最初で呼びます。Repo 自身の設定がその後に来るようにするためです。

```rust
fn tracked<E: EntityTrait>(
    e: RepoConfig<'_, E>,
    flag: E::Column,
    created: E::Column,
    modified: E::Column,
) -> RepoConfig<'_, E> {
    e.soft_delete(flag)
        .created_column(created)
        .modified_column(modified)
}
```

並び順の列の名前は自由です（`seq` はこの例の決まりです）。並び順の列の無い中間テーブルは並び順を持たず、組は主キーの順に読みます。

## 3. Repo

Entity ごとに Repo を書きます。設定・検証・フック（`impl Repo`）と、アクセスの決まり（`impl TablePolicy`・`impl EntityPolicy`）です。`DefaultRepo<E>` は、すべてが既定の Repo です。

```rust
type CustomersRepo = DefaultRepo<customers::Entity>;
type OrderItemsRepo = DefaultRepo<order_items::Entity>;
type TagsRepo = DefaultRepo<master_tags::Entity>;

pub struct OrdersRepo;

impl OrdersRepo {
    pub const CUSTOMER: BelongsToOf<Self, CustomersRepo> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    pub const ITEMS: HasManyOf<Self, OrderItemsRepo> =
        HasManyOf::new("items", order_items::Column::OrderId);
    pub const TAGS: ManyToManyOf<Self, OrderTagsRepo, TagsRepo> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

#[async_trait]
impl Repo for OrdersRepo {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        use orders::Column::{Created, IsActive, Modified};
        tracked(e, IsActive, Created, Modified)
            .label("Order")
            .field(orders::Column::Title, |f| f.label("Title"))
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
            .default_contain(["customer", "items"])
    }

    fn validate(&self, input: &ValidationInput<'_, orders::Entity>, errors: &mut FieldErrors) {
        if input.after.title.try_as_ref().is_some_and(|t| t.trim().is_empty()) {
            errors.add("title", "required", "Enter a title");
        }
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut orders::ActiveModel,
        mode: WriteMode,
        _before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Add && am.title.is_not_set() {
            am.title = Set("Untitled".to_string());
        }
        Ok(())
    }
}

pub struct OrderTagsRepo;

#[async_trait]
impl Repo for OrderTagsRepo {
    type Entity = setting_order_tags::Entity;

    // `attach` and `sync` set only the two foreign keys; a new pair goes last until `reorder`.
    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut setting_order_tags::ActiveModel,
        mode: WriteMode,
        _before: Option<&setting_order_tags::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Add && am.seq.is_not_set() {
            am.seq = Set(i32::MAX);
        }
        Ok(())
    }
}

impl TablePolicy for OrderTagsRepo {}
impl EntityPolicy for OrderTagsRepo {}
```

関連は Repo の定数として宣言するので、外部キーは型付きの列になります。

| 宣言 | 外部キーがある表 | 設定 |
|---|---|---|
| `BelongsToOf<S, T>` | `S`（この Entity） | `binding_key`・`finder` |
| `HasManyOf<S, T>` | `T`（子） | `filter`・`sort`・`label`・`binding_key`・`finder` |
| `HasOneOf<S, T>` | `T`（子） | `filter`・`label`・`binding_key`・`finder` |
| `ManyToManyOf<S, J, T>` | `J`（中間テーブル） | `filter`・`sort`・`label`・`binding_key`・`target_binding_key`・`finder` |

宣言は、表のつなぎ方と行の読み方だけを決めます。保存や削除の設定はありません。行を保存しても関連には書き込みません。関連の操作は、アプリが1つずつ呼びます（[7章](#7-書く)）。

`filter` と `finder` は読む行を絞り、hasMany・hasOne・多対多の宣言を読み取り専用にします。その宣言を通した操作は、書き込む前に `Db` エラーになります。書き込むときは、絞り込んだ `bulk_items` とは別に宣言した `items` のように、条件の無い宣言を使います。`sort` と `label` は書き込みを制限しません。`sort` が並び順の列を書くこともありません。

`initialize` で使えるほかの設定:

| メソッド | 用途 |
|---|---|
| `label`・`labels`・`field(列, \|f\| f.label(..).default(..))` | ラベルと、項目ごとの設定 |
| `default(列, json)`・`default_from(列, 動的な既定値)` | 追加のときの、固定の既定値とリクエストごとの既定値（`CurrentUserId`・`RefBy`・自分の `DynamicDefault`） |
| `hidden(列)` | 読まない・書かない・見せない |
| `unique([列])`・`warn_duplicate([列])` | 一意の確かめと、重なりの Warning |
| `default_contain([名前])` | `get_detail` と `contain_default` で読む関連 |
| `display_field(列)` | 行のラベルに使う列 |
| `skip_observer(名前)` | この Entity では observer を呼ばない |
| `extension(値)` | アプリの値を付ける（`Registry::extension` で読む） |

```rust
struct NotesRepo;

impl Repo for NotesRepo {
    type Entity = customer_notes::Entity;

    fn initialize(
        e: RepoConfig<'_, customer_notes::Entity>,
    ) -> RepoConfig<'_, customer_notes::Entity> {
        e.created_column(customer_notes::Column::Created)
            .modified_column(customer_notes::Column::Modified)
            .default(customer_notes::Column::Body, json!("(empty)"))
            .default_from(customer_notes::Column::CustomerId, CurrentUserId)
    }
}

impl TablePolicy for NotesRepo {}
impl EntityPolicy for NotesRepo {}
```

## 4. Policy

| メソッド | 既定 | 決めること |
|---|---|---|
| `TablePolicy::can(ctx, action)` | 権限の文字列 `entity.<名前>.<操作>` | その操作をしてよいか |
| `TablePolicy::scope(ctx, action)` | すべての行 | 見える・変えられる行（SQL の条件） |
| `TablePolicy::columns(ctx)` | すべての列 | 読める列・書ける列と、行ごとに隠す列 |
| `TablePolicy::can_contain(ctx, name)` | true | その関連を読んでよいか |
| `EntityPolicy::can_add`・`can_edit`・`can_delete` | true | 行の値を見て、行ごとに決める |

```rust
#[async_trait]
impl TablePolicy for OrdersRepo {
    async fn scope(&self, ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        if action == Action::View || ctx.identity().can("entity.orders.all") {
            return Ok(Condition::all());
        }
        Ok(Condition::all().add(orders::Column::Title.not_like("locked%")))
    }

    async fn columns(&self, ctx: &Context) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        let access = ColumnAccess::all();
        Ok(if ctx.identity().can("entity.orders.rename") {
            access
        } else {
            access.read_only(orders::Column::Title)
        })
    }
}

#[async_trait]
impl EntityPolicy for OrdersRepo {
    async fn can_delete(&self, _ctx: &Context, model: &orders::Model) -> Result<bool, RepoError> {
        Ok(model.customer_id != 0)
    }
}
```

- `can` が偽なら、ログイン中は `Forbidden`、未ログインは `Unauthenticated` になります。`scope` の外の行は `NotFound` です。
- `TablePolicy` の答えは、1つの `Context` の中で使い回します。`EntityPolicy` は行ごとに呼びます。
- `ctx.repo::<R>().unchecked()` は、Policy の判定をすべて飛ばします（シード・バッチ・ログイン用）。
- `ctx.repo::<R>().can(action)` と `.columns()` で、操作をせずに答えだけを読めます（ボタンを出すかどうか、など）。

Identity: アプリのユーザーの型に `Identity`（`user_id`・`has_permission`）を実装するか、`BasicIdentity::user(id, role, PermissionSet::new(["entity.orders.*"]))`・`anonymous()`・`system()` を使います。`identity.can(..)` は、システムなら常に true、未ログインなら常に false です。

## 5. Registry と Context

Registry は、起動のときに1回作ります。

```rust
let mut registry = Registry::new(&[("orders", "Order")], &[("title", "Title")]);
tracked(
    registry.add(CustomersRepo::new()),
    customers::Column::IsActive,
    customers::Column::Created,
    customers::Column::Modified,
);
tracked(
    registry.add(OrderItemsRepo::new()),
    order_items::Column::IsActive,
    order_items::Column::Created,
    order_items::Column::Modified,
)
.order_column(order_items::Column::Seq);
registry
    .add(OrderTagsRepo)
    .order_column(setting_order_tags::Column::Seq);
registry
    .add(TagsRepo::new())
    .activatable(master_tags::Column::IsActive);
registry.add(OrdersRepo);
registry.add(NotesRepo);
registry.observe(AuditLog);
registry.set_messages(&[("required", "必須です"), ("max_length", "{max} 文字以内")]);
registry.verify();
let registry = Arc::new(registry);
```

2つの配列は、Entity の名前と列の名前からラベルへの辞書です。`verify()` は、関連の相手が登録されていない、外部キーの型が合わない、などの誤りで panic します。

リクエストごとに `Context` を作ります。

```rust
let identity = BasicIdentity::user(1, None, PermissionSet::new(["*"]));
let ctx = Context::new(identity, db.clone(), AuthzMark::default(), registry.clone());
```

`AuthzMark` は、どれかの操作が認可を通ったことの印です。リクエストの処理の側で `ctx.authz().is_marked()` を見れば、何も確かめなかった処理を断れます。

登録した Repo 名で関連を調べるには `registry.associations("orders")`、名前で一つ選ぶには `registry.association("orders", "items")` を使います。`registry.associations_between("orders", "order_items")` はこの向きの関連を列挙します。`registry.incoming_associations("orders")` は参照元のメタデータと関連の組を返します。これらは登録情報です。外部への公開時には別途権限を確認してください。

## 6. 読む

```rust
let orders = ctx.repo::<OrdersRepo>();
let one = orders.get(order.id).await?;
let recent = orders
    .find()
    .filter(orders::Column::Title.contains("Sec"))
    .order_by_desc(orders::Column::Created)
    .limit(20)
    .all()
    .await?;
let n = orders.find().count().await?;
```

関連は `contain` で読み（関連ごとに `IN` の1回のクエリ）、`related` で取り出します。

```rust
let rows = orders
    .find()
    .contain(OrdersRepo::CUSTOMER)
    .contain(OrdersRepo::ITEMS)
    .all()
    .await?;
for row in &rows {
    let customer = row.related(OrdersRepo::CUSTOMER).expect("contained"); // Option<&Loaded<..>>
    let items = row.related(OrdersRepo::ITEMS).expect("contained"); // &[Loaded<..>]
}
let json = orders.to_json(&rows).await?;
let items = orders.load(&recent, OrdersRepo::ITEMS).await?; // order id -> Vec<order_items::Model>
```

- 論理削除した行は読みません。関連の相手も、相手の Repo の Policy を通ります。
- `to_json` は、この Identity が読める列だけを出します。
- `get_detail(id)` は、`default_contain` の関連を付けて1件を読みます。

## 7. 書く

```rust
let order = orders
    .save(orders::ActiveModel {
        customer_id: Set(customer.id),
        title: Set("First".into()),
        ..Default::default()
    })
    .await?;
```

`save` は追加か更新をします。Policy・`validate`・一意と参照先の確かめ・フックを通し、`created`・`modified`・有効フラグを入れます。エラーは `RepoError` で、`Validation(errors)`・`Forbidden`・`NotFound`・`Duplicate` などです。

主キーを指定して追加する場合も含め、追加専用の操作は `insert(am)` です。更新専用の `update(id, changes)` では、変更データの主キーは省略するか、同じ値を指定します。違う値は `ManagedColumn`、該当行がない場合や編集範囲外は `NotFound` になります。

関連: `save` は、その行だけを書きます。子・中間テーブルの行・親の belongsTo の外部キーは、アプリが呼ぶ操作で書きます。1つずつでも、1つの編集にまとめても呼べます。

```rust
use cakedome::repo::Child;

let item = order_items::ActiveModel {
    name: Set("Pen".into()),
    seq: Set(1),
    ..Default::default()
};
let mut edit = orders
    .edit_relations_if(order.id, orders::Column::Modified.eq(order.modified))
    .await?;
let ids = edit
    .has_many(OrdersRepo::ITEMS)
    .append(vec![Child::Insert(item)])
    .await?;
edit.belongs_to_many(OrdersRepo::TAGS).sync(vec![tag.id]).await?;
edit.has_many(OrdersRepo::ITEMS).reorder(ids).await?;
let order = edit.finish().await?;

let tags = orders.belongs_to_many(OrdersRepo::TAGS, order.id);
tags.detach(vec![tag.id]).await?;
tags.attach(vec![tag.id]).await?;
```

| 種類 | ハンドル | 操作 |
|---|---|---|
| belongsTo | `belongs_to(A, id)` | `select(target)`・`clear()` |
| hasOne | `has_one(A, id)` | `current()`・`insert(am)`・`update(changes)`・`set(am)`・`delete()`・`nullify()` |
| hasMany | `has_many(A, id)` | `insert(am)`・`update(id, changes)`・`append(rows)`（`Child::Insert`・`Child::Update`）・`delete(id)`・`delete_all()`・`nullify(id)`・`reorder(ids)` |
| 多対多 | `belongs_to_many(A, id)` | `attach(ids)`・`detach(ids)`・`sync(ids)`・`update_join(target, changes)`・`reorder(targets)` |

- 操作で指定しなかった行は、そのまま残ります。`append(vec![])` は何も変えません。子を削除するのは `delete` と `delete_all` だけです。`sync` が消すのは中間テーブルの行だけで、タグ自体は残ります。
- 子の外部キーと、中間テーブルの行の2つのキーは、cakedome が親から入れます。自分で入れると `ManagedColumn` です。別の親の子は `NotFound`、選べない相手は `invalid_ref` になります。
- 子と中間テーブルの行は、それぞれの Repo を通して書きます。その Policy・列の権限・検証・フック・observer が働きます。親の関連を編集するには、親の Edit の権限が要ります。
- `nullify` は子を残し、外部キーを NULL にします。NULL を許さない列なら `required` のエラーで、代わりに子を削除することはしません。
- `delete_all`・`sync`・`reorder` は、親のすべての行が利用者に見えるときだけ動きます（見えなければ `Forbidden`）。`reorder` には、すべての ID をちょうど1回ずつ渡します（`duplicate`・`not_found`・`incomplete`）。並び順の列に1から番号を振ります。
- `orders.has_many(..)` などのハンドルは、操作ごとに別のトランザクションで動きます。`.only_if(条件)` を付けると、`edit_relations_if` と同じく先に親の条件を確かめます。
- `edit_relations(id)` は親をロックします。`edit_relations_if(id, 条件)` は、権限を確かめた後に親の条件を1回だけ確かめます（偽なら `Conflict`）。親の列は `edit.update(changes)` で変えます。`finish` は、子や組だけが変わったときに親の `modified` を1回進めて確定します。どれかの操作が失敗していれば、`finish` は編集全体を取り消します。`finish` せずに捨てても取り消されます。
- `insert_relations(am)` は新しい親を追加し、最初の子と組を、新しい行の Edit の権限なしで足せる編集を返します。

トランザクションと条件付きの保存:

```rust
let tx = ctx.begin().await?;
let current = tx.repo::<OrdersRepo>().get(order.id).await?;
let mut am = current.clone().into_active_model();
am.title = Set("Second".into());
tx.repo::<OrdersRepo>()
    .save_if(am, orders::Column::Modified.eq(current.modified))
    .await?; // Conflict if someone saved in between
tx.commit().await?;
```

`save_if(am, 条件)` は、行が条件を満たすときだけ更新します。行をロックし、ふだんの権限と範囲を確かめた後、同じトランザクションで条件を確かめます。条件が偽なら `Conflict` で、何も変えず、フックも observer も呼びません。条件には、バージョンの列（`Column::Version.eq(読んだ値)`。次の番号は `am` に入れる）、DB から読んだ `modified`、`Column::Status.eq("draft")` のような業務の条件、またそれらを `Condition::all()` でまとめたものを使えます。`save` と `update` は条件を確かめません。

自分で確かめたいことがあるときは、`find().lock_exclusive()` で行を `SELECT … FOR UPDATE` で読み、トランザクションの終わりまでロックできます（SQLite には行のロックがありません）。

`commit` せずに `Transaction` を捨てると、取り消されます。入れ子の `begin` は savepoint になります。

同じトランザクションで Repo の保存・削除と並行して読み取り・保存・削除・`touch` を呼ぶと、先の処理が savepoint を確定するか取り消すまで、次の処理は SQL の実行を待ちます。失敗した処理の変更だけが取り消されます。フック内の読み書きには、フックに渡された `Context` を使ってください。自分で savepoint を開くときは、先にほかの処理の完了を待ち、確定または取り消しまで、いちばん内側のトランザクションを使ってください。

`ctx.conn()` で直接 SQL を実行すると、このロックを通りません。フックや Policy の中でも、同じトランザクションのほかの処理と順に await してください。直接実行した SQL が接続を使用中に保存が打ち切られると、SeaORM が panic し、トランザクションが開いたままの接続がプールに戻ることがあります。

PostgreSQL では、プール作成時に次の検査を追加することを推奨します。接続を返すときに、SQLx がトランザクションの継続を検出したら、その接続を閉じます。

```rust
use sea_orm::{ConnectOptions, Database, sqlx::Connection as _};

let mut options = ConnectOptions::new(url);
options.map_sqlx_postgres_pool_opts(|pool| {
    pool.after_release(|conn, _| Box::pin(async move { Ok(!conn.is_in_transaction()) }))
});
let db = Database::connect(options).await?;
```

すでに `after_release` を使っている場合は、既存のコールバックに検査を加えてください。この検査で panic 自体は防げません。SQL で直接 `BEGIN` した場合など、SQLx が追跡していないトランザクションは検出できません。

MySQL のデッドロックなどで、トランザクションが使えなくなることがあります。その後の Repo の操作と `commit` はエラーになるので、取り消して、トランザクションの最初からやり直してください。

SQLite では、保存・削除の読み取りと書き込みの間に別の接続が書くと、待たずに `database is locked` で失敗することがあります。もう一度実行してください。

削除:

| メソッド | `SoftDelete` | `Activatable` | `HardDelete` |
|---|---|---|---|
| `delete(id)` | 有効フラグを false にする | `NotDeletable` | 行を消す |
| `purge(id)` | 行を消す（無効にした行も） | 行を消す | 行を消す |

どちらも `can(Delete)`・`scope`・`before_find`・`can_delete` を確かめ、削除のフックを呼びます。子や中間テーブルの行は変えません。登録した hasMany・hasOne・多対多の行が親を参照している間は、`RepoError::Restricted(関連名)` で失敗します。論理削除では、論理削除されていない行を数えます（`Activatable` で無効にした行も数えます）。物理削除と `purge` では、論理削除済みの行も数えます。利用者に見えない行や、`filter`・`finder` の外の行も数えます。

子と一緒に親を削除するときは、先に子を外します。

```rust
let mut deletion = orders.begin_delete(order.id).await?;
deletion.has_many(OrdersRepo::ITEMS).delete_all().await?;
deletion.belongs_to_many(OrdersRepo::TAGS).detach_all().await?;
deletion.finish().await?;
```

`begin_delete` は、親の Delete の権限を確かめ（Edit の権限は要りません）、親をロックして、`before_delete` を1回呼びます。削除の途中でできるのは、子の削除、外部キーの NULL 化（`nullify`）、中間テーブルの行をすべて外すこと（`detach_all`。相手が論理削除済みや存在しない行も外します）だけで、それぞれ子や中間テーブルの Repo の権限で確かめます。`finish` は参照をもう一度確かめてから親を削除します。どこかで失敗したとき、または `finish` せずに捨てたときは、子の変更も取り消します。タグ自体は残ります。

## 8. リクエストの値を保存する

`patch` は JSON の本文を、1段目の検証をしながら ActiveModel にします。`save_patch` は、それを1つのトランザクションで保存します。

```rust
let body = json!({"data": {"title": "Third"}});
let patch = orders.patch(Some(order.id), &body).await?;
let saved = orders.save_patch(patch).await?;
```

| キー | 意味 |
|---|---|
| `data` | 1行の列の値 |
| `acceptWarnings` | ユーザーが受け入れた Warning のキー |

行が変わっていないときだけ保存するには、`save_patch_if` に条件を渡します。条件は `save_if` と同じく確かめ、偽なら今の行を持つ `Conflict { current }` を返します。

```rust
let patch = orders.patch(Some(order.id), &body).await?;
let saved = orders
    .save_patch_if(patch, orders::Column::Modified.eq(read_at))
    .await?;
```

`patch` は、本文の最上位の `modified` を読みません。あれば `BadRequest` にします。まだ送ってくるクライアントが、確かめが無くなったことに気づかないまま保存しないようにするためです。値は本文から取り出して、条件として渡します。

`patch` が変換するのは1行だけです。`data` に関連の名前があれば `unknown` の項目エラーに、本文に `associated` があれば `BadRequest` になります。関連は、行の保存の後か同じ `edit_relations` の中で、[7章](#7-書く)の操作で保存します。

何が起きたかは `PatchError` で分かります。`Invalid(FieldErrors)`・`Conflict { current }`・`Warnings(..)`・`BadRequest(..)`・`Repo(RepoError)` です。`FieldErrors` は `{"title": [{"code": "required", "message": "This field is required"}]}` の形の JSON になり、値のあるエラーには `params`（例: `{"max": 50, "unit": "chars"}`）が付きます。

更新時の `save_patch` は、権限（`save_patch_if` なら条件も）を確かめてから、今の行と同じ値を入力から外します。同じ値だけを送った場合もルールの段は実行しますが、UPDATE は行わず、`modified` も変わらず、observer も呼びません。コードから `save` で列を明示的に `Set` した場合は、今と同じ値でも書き込みます。

**保存後に親を再取得するとき**　`save_patch`・`edit.update`・`finish` が返す行は、すべてのフックが終わった時点で読み直したものではありません。
例えば、`edit.update` の後に明細の `after_save` が注文の合計金額を別途更新すると、`finish` が返す注文の合計金額や `modified` が古いままのことがあります。
その日時を次の編集の条件に使うと、ほかの人が編集していなくても競合することがあります。

最新の値が必要な場合は、保存後にアプリ側で `let current = orders.get(saved.id).await?;` として読み直します。
通常の閲覧権限と `before_find` の絞り込みが適用されます。次の編集には、読み直した内容とその `modified` を一緒に使います。

## 9. フックと observer

| フック | 呼ばれるとき |
|---|---|
| `before_find` | 行を読む前。条件と並びを足す |
| `before_marshal`・`after_marshal` | リクエストの値の変換の前と後 |
| `validate` | すべての保存の、検証の2段目（ルールの段の一部） |
| `warnings` | リクエストの値からの保存の Warning |
| `before_rules`・`after_rules` | ルールの段（`validate`・参照先・一意の確かめ）の前と後。`after_rules` はエラーを直せる |
| `before_save`・`after_save` | 書き込みの前と後（トランザクションの中） |
| `after_save_commit`・`after_delete_commit` | いちばん外のトランザクションが確定した後 |
| `before_delete`・`after_delete` | 削除と purge の前と後 |

**フックと関連の操作**　行を保存すると、その行のフックだけが呼ばれます。関連の操作は、書いた子や中間テーブルの行のフックと observer を呼び、親の `before_save`・`after_save` は呼びません。子や組だけが変わったとき、`finish` は `touch` と同じように親の `modified` を進め、親の保存のフックと observer は呼びません。`edit.update` と belongsTo の操作は親の行を書くので、親のフックが呼ばれます。`begin_delete` は、始めに親の `before_delete` を、`finish` で `after_delete` を呼びます。

書く列が無い更新（主キーだけを送ったとき）は、`before_rules` が値を入れても書きません。

observer は、すべての Entity の保存と削除で、トランザクションの中で呼ばれます。

```rust
struct AuditLog;

#[async_trait]
impl ChangeObserver for AuditLog {
    fn name(&self) -> &'static str {
        "audit"
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        tracing::info!(table = change.table, id = %change.id, kind = change.kind.as_str());
        Ok(())
    }
}
```

`change.before` と `change.after` に、行が JSON で入ります。observer の中では SeaORM で直接書いてください。Repo を通して書くと、その書き込みでもう一度 observer が呼ばれます。

フックと observer は、保存のトランザクションの中で動きます。PostgreSQL では、文が1つ失敗するとトランザクション全体が使えなくなるので、フックがエラーを無視しても、保存は失敗します。エラーの後も続けたいときは、savepoint の中で実行してください。

```rust
let savepoint = ctx.begin().await?;
let written = log.insert(&savepoint.conn()).await;
if let Err(error) = savepoint.finish(written).await {
    tracing::warn!(%error, "audit log not written");
}
```

## 10. 文言

検証のエラーには `code`・`params`・`message` があります。既定の文言は英語で、表を渡すと変えられます。

```rust
registry.set_messages(&[("required", "必須です"), ("max_length", "{max} 文字以内")]);
```

キーと既定の型紙の一覧は `cakedome::messages::DEFAULTS` にあります。表に無いキーは既定の文言のままです。

## 11. Context に入れる値

「誰か」ではない値を、Policy やフックに渡せます。

```rust
struct RequestInfo {
    locale: String,
}

let ctx = Context::new(identity, db, AuthzMark::default(), registry)
    .with_extension(RequestInfo { locale: "ja".into() });
let locale = ctx.extension::<RequestInfo>().map(|r| r.locale.as_str());
```

入れた値は、トランザクションと確定の後のフックにも引き継ぎます。値は Context を作るときに入れてください。

## 12. 層を作る

`cakedome::layer` には、登録したすべての Entity を扱う汎用の層（名前で Repo を引く JSON の API など）を作るための部品があります。`JsonFor`・contain の木・`load_related`・`read_in`・値の変換などです。0.x の間は変わることがあります。業務コードでは使いません。
