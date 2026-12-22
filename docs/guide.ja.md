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

Entity は、ふつうの SeaORM の Entity（`DeriveEntityModel`。`Relation` は空）です。関連は、Entity ではなく Dome に宣言します。

1. [準備](#1-準備)
2. [テーブルの設定](#2-テーブルの設定)
3. [Dome](#3-dome)
4. [権限](#4-権限)
5. [Registry と Context](#5-registry-と-context)
6. [読む](#6-読む)
7. [書く](#7-書く)
8. [リクエストの値を保存する](#8-リクエストの値を保存する)
9. [フックと observer](#9-フックと-observer)
10. [文言](#10-文言)
11. [Context に入れる値](#11-context-に入れる値)
12. [層を作る](#12-層を作る)

## 1. 準備

このガイドの例は 0.3 の API を使います。

```toml
[dependencies]
cakedome = "0.3"
sea-orm = { version = "2.0", features = ["macros", "sqlx-mysql", "runtime-tokio-rustls"] }
```

アプリが使う DB ドライバーと非同期ランタイムを SeaORM の側で有効にしてください。SQLite で文字列キーを使う場合は、`Registry::verify_keys` が列の照合順序を読み取れるように、cakedome の `sqlite` feature も有効にします。よく使う部品は、次の2行で入ります。

```rust
use cakedome::prelude::*;
use sea_orm::entity::prelude::*;
```

MySQL では、分離レベルを READ COMMITTED（PostgreSQL の既定と同じ）にしてください。MySQL の既定のままだと、先に何かを読んだトランザクションには、子や中間テーブルの行がその最初の読み取りの時点の内容に見えます。親をロックした後の `sync` でも、古い一覧を使うことがあります。DB サーバー（`transaction_isolation`）か、接続プールで設定します。

```rust
use sea_orm::{ConnectOptions, Database, sqlx::Executor as _};

let mut options = ConnectOptions::new(url);
options.map_sqlx_mysql_pool_opts(|pool| {
    pool.after_connect(|conn, _| {
        Box::pin(async move {
            conn.execute("SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED")
                .await?;
            Ok(())
        })
    })
});
let db = Database::connect(options).await?;
```

## 2. テーブルの設定

cakedome は、表や列の名前から何も推測しません。各 Dome が、管理する列を `Dome::initialize` か、`Registry::add` が返す `DomeConfig` で指定します。何も指定しない表には管理する列が無く、`delete` は行を消します。

| 設定 | 意味 |
|---|---|
| `soft_delete(列)` | `delete` は Boolean のフラグを false にする。読むのはフラグが true の行だけ |
| `activatable(列)` | 行はフラグで無効にし、削除しない。無効な行も読む |
| `hard_delete()` | `delete` は行を消す（既定） |
| `created_column(列)`・`modified_column(列)` | 追加と更新で cakedome が入れる DateTime の列 |
| `order_column(列)` | 子と中間テーブルの行を読むときの並び順に使う列。数値・名前・日付など、DB が並べられる型ならよい。同じ値の行は主キーの順。書くのはアプリ |

`soft_delete`・`activatable`・`hard_delete` は最後の指定が勝ちます。管理する列もそれぞれ最後の指定が勝ち、`hard_delete` の前に指定したフラグはもう管理しません。列が役割に合わなければ、登録のときに panic します。フラグは Boolean、日時の列は DateTime、並び順の列は `Integer` です。

共通の決まりは関数にして、各 Dome の最初で呼びます。Dome 自身の設定がその後に来るようにするためです。

```rust
fn tracked<E: EntityTrait>(
    e: DomeConfig<'_, E>,
    flag: E::Column,
    created: E::Column,
    modified: E::Column,
) -> DomeConfig<'_, E> {
    e.soft_delete(flag)
        .created_column(created)
        .modified_column(modified)
}
```

並び順の列の名前は自由です（`seq` はこの例の決まりです）。並び順の列の無い中間テーブルは並び順を持たず、組は主キーの順に読みます。

**一意索引。** cakedome は索引を作りません。2つのトランザクションが同時に書いても値を1つに保てるのは、DB だけです。次に付けてください。

- hasOne の外部キー
- 多対多の中間テーブルの、2つのキーの組
- `unique` で宣言した組

cakedome は、利用者が読めるエラーを返すために、書く前にこれらを確かめます。2つのトランザクションが同時に確かめを通ったときは、索引が後の行を断り、保存は `RepoError::Duplicate` を返します。索引が無ければ、両方の行が残ります。`soft_delete` の表では、削除済みの行を索引から除きます。PostgreSQL と SQLite は `CREATE UNIQUE INDEX … ON billings (customer_id) WHERE is_active`、MySQL は `… ON billings ((CASE WHEN is_active THEN customer_id END))` です。

## 3. Dome

Entity ごとに Dome（`impl Dome`）を書きます。設定・権限・検証・フックをまとめて書きます。どのメソッドにも既定があるので、何も要らない Dome は Entity を指定するだけです。`DefaultDome<E>` は、すべてが既定の Dome です。Entity の行は、`ctx.repo::<D>()` が返す `Repo` を通して読み書きします（[6章](#6-読む)）。

```rust
type CustomersDome = DefaultDome<customers::Entity>;
type OrderItemsDome = DefaultDome<order_items::Entity>;
type TagsDome = DefaultDome<master_tags::Entity>;

pub struct OrdersDome;

impl OrdersDome {
    pub const CUSTOMER: BelongsToOf<Self, CustomersDome> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    pub const ITEMS: HasManyOf<Self, OrderItemsDome> =
        HasManyOf::new("items", order_items::Column::OrderId);
    pub const TAGS: ManyToManyOf<Self, OrderTagsDome, TagsDome> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

#[async_trait]
impl Dome for OrdersDome {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        use orders::Column::{Created, IsActive, Modified};
        tracked(e, IsActive, Created, Modified)
            .display_field(orders::Column::Title)
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["customer", "items"]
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

pub struct OrderTagsDome;

#[async_trait]
impl Dome for OrderTagsDome {
    type Entity = setting_order_tags::Entity;

    // `attach` and `sync` set only the two foreign keys; a new pair goes last.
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
```

関連は Dome の定数として宣言するので、外部キーは型付きの列になります。

| 宣言 | 外部キーがある表 | 設定 |
|---|---|---|
| `BelongsToOf<S, T>` | `S`（この Entity） | `binding_key`・`finder` |
| `HasManyOf<S, T>` | `T`（子） | `filter`・`sort`・`binding_key`・`finder` |
| `HasOneOf<S, T>` | `T`（子） | `filter`・`binding_key`・`finder` |
| `ManyToManyOf<S, J, T>` | `J`（中間テーブル） | `filter`・`sort`・`binding_key`・`target_binding_key`・`finder` |

宣言は、表のつなぎ方と行の読み方だけを決めます。保存や削除の設定はありません。行を保存しても関連には書き込みません。関連の操作は、アプリが1つずつ呼びます（[7章](#7-書く)）。

`filter` と `finder` は読む行を絞り、hasMany・hasOne・多対多の宣言を読み取り専用にします。その宣言を通した操作は、書き込む前に `Db` エラーになります。書き込むときは、絞り込んだ `bulk_items` とは別に宣言した `items` のように、条件の無い宣言を使います。`sort` は書き込みを制限せず、並び順の列を書くこともありません。

belongsTo の `finder` は、相手を読むときと `belongs_to(A, id).select(相手)` に効きます。保存のときの参照先の確かめには効きません。保存では、相手の Dome を通して利用者が選べる行かだけを、外部キーの列ごとに1回確かめます。すべての保存で守る決まりは `validate` に書きます。関連は、それぞれの Entity の主キーでつなぎます。主キーの列名は問いませんが、1列である必要があります。

`initialize` で使えるほかの設定:

| メソッド | 用途 |
|---|---|
| `default(列, json)`・`default_from(列, 動的な既定値)` | 追加のときの、固定の既定値とリクエストごとの既定値（`CurrentUserId`・`RefBy`・自分の `DynamicDefault`）。送られなかった列のうち、利用者が書ける列にだけ入る。書けない列は入れないままなので、`before_save` か DB の既定値で補う |
| `hidden(列)` | 読まない・書かない・見せない |
| `unique([列])` | 一意の確かめ |
| `display_field(フィールド)` | 行を表す列か仮想フィールド。関連の相手の JSON の `_label` に使う |
| `virtual_field(フィールド, \|f\| f.value(..))` | JSON に出す、行ごとに計算する値（下記） |
| `skip_observer(名前)` | この Entity では observer を呼ばない |
| `extension(値)` | アプリの値を付ける（`Registry::extension` で読む） |

```rust
struct NotesDome;

impl Dome for NotesDome {
    type Entity = customer_notes::Entity;

    fn initialize(
        e: DomeConfig<'_, customer_notes::Entity>,
    ) -> DomeConfig<'_, customer_notes::Entity> {
        e.created_column(customer_notes::Column::Created)
            .modified_column(customer_notes::Column::Modified)
            .default(customer_notes::Column::Body, json!("(empty)"))
            .default_from(customer_notes::Column::CustomerId, CurrentUserId)
    }
}
```

### 仮想フィールド

仮想フィールドは、Dome が JSON にする行ごとに計算する値です（2つの列から作る氏名など）。Rust の型で、JSON の形と Schema での `column_type` が決まります。型は `String`・`i32`・`i64`・`bool`・`NaiveDate`・`DateTime<Utc>`・`Decimal` と、それぞれの `Option` です。`Decimal` には `f.decimal(precision, scale)` が要ります。

```rust
impl UsersDome {
    const FULL_NAME: VirtualField<users::Entity, String> = VirtualField::new("full_name");
}

fn full_name<'a>(_ctx: &'a Context, row: &'a users::Model) -> VirtualFuture<'a, String> {
    Box::pin(async move { Ok(format!("{} {}", row.last_name, row.first_name)) })
}

// initialize の中
e.virtual_field(Self::FULL_NAME, |f| f.value(full_name))
    .display_field(Self::FULL_NAME)
```

- `to_json` は、読める仮想フィールドを列の後ろに出します。`contain` の相手と `_joinData` にも出し、`display_field` にしたものは `_label` に使います。行ごとに1回、1つずつ順に計算します。計算の関数の `Err` は、`null` にせず呼び出し元へ返します。
- `ColumnAccess::hide(Self::FULL_NAME)` で列と同じく隠せます。隠したものは計算せず、`display_field` を隠すと `_label` は主キーになります。計算に使う列を隠しても、計算した値は隠れません。両方を隠してください。
- Schema には計算せずに、`read_only` と `is_virtual` を true にして載せます。`patch` は仮想フィールドを受け付けません（`read_only`。隠したものは `unknown`）。DB には書かず、検索条件と並べ替えには列だけを使えます。
- 計算の関数は非同期で `Context` を受け取るので、DB を読めます。行ごとの問い合わせはまとまりません。一覧では、行に要るものを一度に読んで `with_extension` で `Context` に入れ、関数の中で読んでください。

## 4. 権限

利用者が何をしてよいかは、`Dome` の3つのメソッドで決めます。どれも `&Context` を受け取る非同期のメソッドなので、DB を読めます。

| メソッド | 既定 | 決めること |
|---|---|---|
| `can(ctx, action)` | 権限の文字列 `entity.<名前>.<操作>` | その操作をしてよいか |
| `row_access(ctx, action)` | すべての行 | 見る・変える・削除する既存の行（SQL の条件） |
| `column_access(ctx)` | すべての列 | 読める列・書ける列と、行ごとに隠す列 |

これらは、3章と同じ `impl Dome for OrdersDome` の中に書きます。

```rust
    async fn row_access(&self, ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        if action == Action::View || ctx.identity().can("entity.orders.all") {
            return Ok(Condition::all());
        }
        Ok(Condition::all().add(orders::Column::Title.not_like("locked%")))
    }

    async fn column_access(
        &self,
        ctx: &Context,
    ) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        let access = ColumnAccess::all();
        Ok(if ctx.identity().can("entity.orders.rename") {
            access
        } else {
            access.read_only(orders::Column::Title)
        })
    }

    async fn before_delete(&self, _ctx: &Context, model: &orders::Model) -> Result<(), RepoError> {
        if model.customer_id == 0 {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }
```

- `can` が偽なら、ログイン中は `Forbidden`、未ログインは `Unauthenticated` になります。`row_access` の外の行は `NotFound` です。`can` を上書きすると既定の判定を置き換えます。権限の文字列も求めるときは、`ctx.identity().can(&entity_permission::<Self>(action))` と組み合わせます。
- 一覧・件数・1件・関連・集計は、同じ View の条件を使います。追加には既存の行が無いので、`row_access` を使いません。
- 1行ごとの判定は `before_save`・`before_delete` に書き、`Err(RepoError::Forbidden)` を返します（[9章](#9-フックと-observer)）。
- 関連は相手の Dome に従います。相手（多対多なら中間テーブルも）を閲覧でき、belongsTo なら外部キーの列を読めるとき、その関連を使えます。
- `can`・`row_access`・`column_access` の答えは、1つの `Context` と、そこから始めたトランザクションの中で使い回します。トランザクションや savepoint の中で得た答えは、取り消すと捨てます。`with_extension` で作り直します。フックは行ごとに呼びます。
- `ctx.repo::<D>().can(action)` と `.column_access()` で、操作をせずに答えだけを読めます（ボタンを出すかどうか、など）。照会だけでは認可の印を付けません。`can(Edit)` は、特定の行を変えられるかまでは答えません。

Identity: アプリのユーザーの型に `Identity`（`user_id`・`has_permission`）を実装するか、`BasicIdentity::user(id, role, PermissionSet::new(["entity.orders.*"]))`・`anonymous()`・`system()` を使います。`identity.can(..)` は、システムなら常に true、未ログインなら常に false です。

`with_denied(patterns)` は、`new` のパターンで許した権限の一部を拒否します。`*` を使えるのは最後の区切りだけで、`entity.*.delete` のような無効なパターンは捨てるので、何も拒否しません。パターンを DB や設定ファイルから読むなら、最初の無効なパターンをエラーで返す `try_with_denied` を使ってください。

シード・バッチ・ログイン前の照会は、`BasicIdentity::system()` で専用の `Context` を作って行います。権限のメソッドを飛ばす方法はありません。システムは既定の `can` を通りますが、Dome の独自の `can`・`row_access`・`column_access`・フック・検査は効きます。`user_id()` は `None` なので、利用者の ID で決める判定では、`is_system()` でシステムを扱います。利用者から届いた値でシステムに切り替えず、システムが読んだ結果をそのまま利用者に返さないでください。

## 5. Registry と Context

Registry は、起動のときに1回作ります。

```rust
let mut registry = Registry::new();
tracked(
    registry.add(CustomersDome::new()),
    customers::Column::IsActive,
    customers::Column::Created,
    customers::Column::Modified,
);
tracked(
    registry.add(OrderItemsDome::new()),
    order_items::Column::IsActive,
    order_items::Column::Created,
    order_items::Column::Modified,
)
.order_column(order_items::Column::Seq);
registry
    .add(OrderTagsDome)
    .order_column(setting_order_tags::Column::Seq);
registry
    .add(TagsDome::new())
    .activatable(master_tags::Column::IsActive);
registry.add(OrdersDome);
registry.add(NotesDome);
registry.observe(AuditLog);
registry.set_messages(&[("required", "必須です"), ("max_length", "{max} 文字以内")]);
registry.verify();
let registry = Arc::new(registry);
```

`verify()` は、関連の相手が登録されていない、外部キーの型が合わない、などの誤りで panic します。

リクエストごとに `Context` を作ります。

```rust
let identity = BasicIdentity::user(1, None, PermissionSet::new(["*"]));
let ctx = Context::new(identity, db.clone(), registry.clone());
```

登録した Dome 名で関連を調べるには `registry.associations("orders")`、名前で一つ選ぶには `registry.association("orders", "items")` を使います。`registry.associations_between("orders", "order_items")` はこの向きの関連を列挙します。`registry.incoming_associations("orders")` は参照元のメタデータと関連の組を返します。これらは登録情報です。外部への公開時には別途権限を確認してください。

## 6. 読む

```rust
let orders = ctx.repo::<OrdersDome>();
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

関連は `contain` で読み（関連ごとに `IN` の1回のクエリ。30,000 行を超えれば、30,000 行ごとに1回）、`related` で取り出します。

```rust
let rows = orders
    .find()
    .contain(OrdersDome::CUSTOMER)
    .contain(OrdersDome::ITEMS)
    .all()
    .await?;
for row in &rows {
    let customer = row.related(OrdersDome::CUSTOMER).expect("contained"); // Option<&Loaded<..>>
    let items = row.related(OrdersDome::ITEMS).expect("contained"); // &[Loaded<..>]
}
let json = orders.to_json(&rows).await?;
let items = orders.load(&recent, OrdersDome::ITEMS).await?; // order id -> Vec<order_items::Model>
```

- 論理削除した行は読みません。関連の相手も、相手の Dome の権限の判定を通ります。
- `to_json` は、この Identity が読める列だけを出します。
- `get_detail(id)` は、`Dome::default_contain` が返す関連を付けて1件を読みます。`find().contain_default()` と、`contain` を指定しない Schema も同じ経路を使います。`get` と `find().all()` は関連を読みません。

`default_contain` は `Context` を受け取るので、画面ごとに読む関連を選べます。経路の深さに上限はありません。cakedome は経路を使うたびに各段を登録した関連と照合し（空の段や登録の無い名前は `Db`）、利用者が使えない段から先は読みません。

```rust
impl OrdersDome {
    fn customer_for(ctx: &Context) -> BelongsToOf<Self, CustomersDome> {
        if ctx.extension::<CorporateScreen>().is_some() {
            Self::CORPORATE_CUSTOMER
        } else {
            Self::CUSTOMER
        }
    }
}

// `impl Dome for OrdersDome` の中
fn default_contain(&self, ctx: &Context) -> Vec<&'static str> {
    vec![Self::customer_for(ctx).name(), "items.product"]
}
```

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

`save` は追加か更新をします。権限を確かめ、`before_save` を呼び、書く値で `validate`・一意と参照先の確かめを行い、`after_save` を呼びます。`created`・`modified`・有効フラグは cakedome が入れます。エラーは `RepoError` で、`Validation(errors)`・`Forbidden`・`NotFound`・`Duplicate` などです。

主キーを指定して追加する場合も含め、追加専用の操作は `insert(am)` です。更新専用の `update(id, changes)` では、変更データの主キーは省略するか、同じ値を指定します。違う値は `ManagedColumn`、該当行がない場合や編集範囲外は `NotFound` になります。

関連: `save` は、その行だけを書きます。子・中間テーブルの行・belongsTo の外部キーは、アプリが呼ぶ操作で書きます。操作は1つずつ別のトランザクションで動きます。まとめるときは、トランザクションの Repo で呼びます。

```rust
let item = order_items::ActiveModel {
    name: Set("Pen".into()),
    seq: Set(1),
    ..Default::default()
};
let tx = ctx.begin().await?;
let in_tx = tx.repo::<OrdersDome>();
in_tx.has_many(OrdersDome::ITEMS, order.id).insert(item).await?;
in_tx
    .belongs_to_many(OrdersDome::TAGS, order.id)
    .sync(vec![tag.id])
    .await?;
tx.commit().await?;

let tags = orders.belongs_to_many(OrdersDome::TAGS, order.id);
tags.detach(vec![tag.id]).await?;
tags.attach(vec![tag.id]).await?;
```

途中の `?` で関数を抜けると、トランザクションを捨て、その中の操作をすべて取り消します。エラーの後のトランザクションは確定できません。続けたいときは、その操作を savepoint の中で呼びます（下で説明します）。

| 種類 | ハンドル | 操作 |
|---|---|---|
| belongsTo | `belongs_to(A, id)` | `select(target)`・`clear()` |
| hasOne | `has_one(A, id)` | `insert(am)`・`update(changes)`・`delete()`・`nullify()` |
| hasMany | `has_many(A, id)` | `insert(am)`・`update(id, changes)`・`delete(id)`・`delete_all()`・`nullify(id)` |
| 多対多 | `belongs_to_many(A, id)` | `attach(ids)`・`detach(ids)`・`detach_all()`・`sync(ids)`・`update_join(target, changes)` |

- 操作で指定しなかった行は、そのまま残ります。子を削除するのは `delete` と `delete_all` だけです。`sync` が消すのは中間テーブルの行だけで、タグ自体は残ります。
- 子や中間テーブルの行の操作に要るのは、親の閲覧だけです（`can(View)` と、`row_access(View)` の中の親。満たさなければ `Forbidden`・`NotFound`）。親は、操作の間に消されないようにトランザクションの終わりまでロックしますが、書きません。親の Edit・保存のフック・`modified` は関わりません。親も変えるときは、同じトランザクションで親の `update`・`save_if`・`touch` を呼びます。
- 「確定した注文には明細を足せない」のような決まりはアプリが書きます。親のフックは呼ばれないので、明細の Dome の `before_save` かサービスで注文を確かめます。
- 子の外部キーと、中間テーブルの行の2つのキーは、cakedome が親から入れます。自分で入れると `ManagedColumn` です。別の親の子は `NotFound`、選べない相手は `invalid_ref` になります。子や中間テーブルの Dome の `before_save` は、そのキーを変えられます。そのときは、変えた値で検証して保存します。
- `update`・`update_join` は、入れた列をすべて列の権限で確かめます（今の行と同じ値の列も）。その後、今の行と違う値だけを書きます。
- 子と中間テーブルの行は、それぞれの Repo を通して書きます。その Dome の権限・列の権限・検証・フック・observer が働きます。
- belongsTo の `select`・`clear` は、`update` と同じく、外部キーを持つ行をその行の Edit の権限と列の権限で更新します。相手の行は変えません。
- `nullify` は子を残し、外部キーを NULL にします。NULL を許さない列なら `required` のエラーで、代わりに子を削除することはしません。
- `delete_all`・`detach_all`・`sync` は、親のすべての行が利用者に見えるときだけ動きます（見えなければ、何も変える前に `Forbidden`）。`detach_all` は、相手が論理削除済みや存在しない中間テーブルの行も外します。対象は始めに決めた行です。前の行のフックが後の行を関連から外していれば `Db`、消していれば `NotFound` です。フックが足した行は残ります。
- 1行の操作（`insert`・`update`・`update_join`）のエラーは、列名をキーにした `Validation` です。`attach`・`detach`・`sync` の入力ごとのエラーは `RepoError::IndexedValidation` で、渡した ID の位置と、中間テーブルの行なら列を持ちます。`tags.1._joinData.note` のようなフォームの項目名は、アプリが組み立てます。関連全体のエラーは、関連名をキーにした `Validation` のままです。
- 子の並び順を変えるときは、アプリが並び順の列を更新します。宣言した `order_column` は、読むときの既定の順に使います。

トランザクションと条件付きの保存:

```rust
let tx = ctx.begin().await?;
let current = tx.repo::<OrdersDome>().get(order.id).await?;
let mut am = current.clone().into_active_model();
am.title = Set("Second".into());
tx.repo::<OrdersDome>()
    .save_if(am, orders::Column::Modified.eq(current.modified))
    .await?; // Conflict if someone saved in between
tx.commit().await?;
```

`save_if(am, 条件)` は、行が条件を満たすときだけ更新します。行をロックし、ふだんの権限・`row_access`・列の権限を確かめた後、`before_save` の前に、同じトランザクションで条件を確かめます。条件が偽なら `Conflict` で、何も変えず、フックも observer も呼びません。条件には、バージョンの列（`Column::Version.eq(読んだ値)`。次の番号は `am` に入れる）、DB から読んだ `modified`、`Column::Status.eq("draft")` のような業務の条件、またそれらを `Condition::all()` でまとめたものを使えます。`save` と `update` は条件を確かめませんが、`row_access` を確かめる前に行をロックするので、書き込むまでに別の接続がその行を変えることはありません。

自分で確かめたいことがあるときは、`find().lock_exclusive()` で行を `SELECT … FOR UPDATE` で読み、トランザクションの終わりまでロックできます（SQLite には行のロックがありません）。例えば、親を更新せずに子を変えるとき、先に親の条件を確かめるのに使えます。

子を変えるトランザクションの順番で結果が変わるときも、トランザクションの最初の読み取りとして、この方法で親をロックしてください。cakedome は順番を決めません。関連の操作は、同じ親への別の操作を待ちますが、子や中間テーブルの行をその Repo で直接保存する処理は待ちません。MySQL では、次の点にも気を付けてください。

- 先に何かを読んだトランザクションの中の操作には、子や中間テーブルの行が、その最初の読み取りの時点の内容に見えます。READ COMMITTED（[準備](#1-準備)）なら、最新の内容に見えます。
- 子を保存してから同じ親への関連の操作をするトランザクションが2つ重なると、デッドロックになります。先に親をロックすれば避けられます。

cakedome も、書き込みを決めるために読む行をロックします。更新する行、関連の操作の親、保存が参照する行（belongsTo の参照先と、`select`・`attach`・`sync` の対象。共有ロック）です。PostgreSQL は、DB のロールがその表の少なくとも1列に `UPDATE` 権限を持たないと、共有ロックでも行のロックを拒否します。書き込む表だけでなく、保存が参照する表にも `UPDATE` 権限を与えてください。`SELECT` 権限だけでは、保存が `permission denied` で失敗します。

`commit` せずに `Transaction` を捨てると、取り消されます。保存・削除・`touch`・関連の操作は、呼んだトランザクションに加わります。トランザクションの外では、1つずつ別のトランザクションで動きます。入れ子の `begin` は savepoint を開きます。

**中で何かが失敗したトランザクションは、取り消すしかありません。** 文が失敗する（`ctx.conn()` で直接流した文も）、書き込みが `Err` を返す（検証エラーや `Conflict` も）、またはそのどちらかが途中で打ち切られると、そのトランザクションの後の読み書き・`begin`・`commit` はすべてエラーになります。ふつうは `?` で抜ければ、トランザクションが捨てられて取り消されます。デッドロックのときは、トランザクションを最初からやり直してください。

失敗の後も続けたいときは、失敗しうる部分を savepoint の中で実行し、`finish` か `rollback` で終えます。

```rust
let tx = ctx.begin().await?;
let mut skipped = Vec::new();
for name in names {
    let customer = customers::ActiveModel {
        name: Set(name),
        ..Default::default()
    };
    let savepoint = tx.begin().await?;
    let added = savepoint.repo::<CustomersDome>().insert(customer).await;
    match savepoint.finish(added).await {
        Ok(_) => {}
        Err(RepoError::Validation(errors)) => skipped.push(errors),
        Err(error) => return Err(error),
    }
}
tx.commit().await?;
```

外側のトランザクションを続けられるのは、この取り消しが成功したときだけです。MySQL のデッドロックはトランザクション全体を終わらせるので、取り消しも失敗します。失敗した savepoint を捨てたり `commit` したりすると、外側も失敗した扱いになります。

1つのトランザクションの操作は、`tokio::join!` などで重ねて呼べますが、1つずつ順に動きます。1つが失敗すると、待っていた操作もエラーになり、すべて一緒に取り消されます。フックの中では、渡された `Context` で読み書きしてください。savepoint を開くときは、先にほかの処理の完了を待ち、終えるまでいちばん内側を使ってください。ほかの文が接続を使っている間に savepoint を捨てると、SeaORM が panic し、トランザクションが開いたままの接続がプールに戻ることがあります。

`ctx.conn()` で `BEGIN`・`COMMIT`・`ROLLBACK` を流さないでください。MySQL では DDL も同じです。cakedome はトランザクションが終わったことに気づけず、その後の文はトランザクションの外で動きます。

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

MySQL では、操作を途中で打ち切った（`tokio::time::timeout` や `select!` などで future を破棄した）トランザクションは、`rollback` を待たずに捨ててください。sqlx-mysql（0.9.1 で確認）は、文の実行中に打ち切られると接続の状態を見失うことがあり、`rollback` が戻らなくなることがあります。

SQLite では、1回の保存・削除は、読む前に書き込みのロックを取り、別の接続が書き終わるのを待ちます（busy timeout まで。既定は5秒）。`begin` で始めたトランザクションがこのロックを取るのは、最初に書くときです。それまでに何かを読んでいて、その後に別の接続が書いていると、待たずに `database is locked` で失敗します。読んでから書くトランザクションは、`begin_immediate` で始めてください。

```rust
let tx = ctx.begin_immediate().await?;
let current = tx.repo::<OrdersDome>().get(order.id).await?;
// decide from `current`, then save through `tx`
tx.commit().await?;
```

PostgreSQL と MySQL では `begin` と同じです。保存やこのトランザクションがロックを持っている間は、フックの中でも、その `Context` で書いてください。別の接続からの書き込みは、ロックが外れるのを待ちます。

削除:

| メソッド | `SoftDelete` | `Activatable` | `HardDelete` |
|---|---|---|---|
| `delete(id)` | 有効フラグを false にする | `NotDeletable` | 行を消す |
| `purge(id)` | 行を消す（無効にした行も） | 行を消す | 行を消す |

どちらも `can(Delete)`・`row_access(Delete)`・`before_find` を確かめ、`before_delete` を呼んでから参照を確かめ、削除して `after_delete` を呼びます。子や中間テーブルの行は変えません。登録した hasMany・hasOne・多対多の行が親を参照している間は、`RepoError::Restricted(関連名)` で失敗します。論理削除では、論理削除されていない行を数えます（`Activatable` で無効にした行も数えます）。物理削除と `purge` では、論理削除済みの行も数えます。利用者に見えない行や、`filter`・`finder` の外の行も数えます。

子と一緒に親を削除するときは、同じトランザクションで先に子を外します。

```rust
let tx = ctx.begin().await?;
let in_tx = tx.repo::<OrdersDome>();
in_tx.has_many(OrdersDome::ITEMS, order.id).delete_all().await?;
in_tx
    .belongs_to_many(OrdersDome::TAGS, order.id)
    .detach_all()
    .await?;
in_tx.delete(order.id).await?;
tx.commit().await?;
```

子と中間テーブルの行は、それぞれの Dome の権限とフックで削除します。親の Delete の権限と `before_delete` は、子を外した後の `in_tx.delete` で確かめます。断られたら、トランザクションを捨てると子の変更も取り消されます。タグ自体は残ります。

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

行が変わっていないときだけ保存するには、`save_patch_if` に条件を渡します。条件は `save_if` と同じく確かめ、偽なら `Conflict` を返します。行は読み直しません。

```rust
let patch = orders.patch(Some(order.id), &body).await?;
let saved = orders
    .save_patch_if(patch, orders::Column::Modified.eq(read_at))
    .await?;
```

`patch` は、本文の最上位の `modified` を読みません。あれば `BadRequest` にします。まだ送ってくるクライアントが、確かめが無くなったことに気づかないまま保存しないようにするためです。値は本文から取り出して、条件として渡します。

年が（UTC で）1〜9999 の外にある日付・日時と、NUL 文字を含む文字列・JSON は、保存できない DB があるため `type` のエラーになります。Rust のコードで入れた値には、この確かめは働きません。

`patch` が変換するのは1行だけです。`data` に関連の名前があれば `unknown` の項目エラーに、本文に `associated` があれば `BadRequest` になります。関連は、行の保存の後に [7章](#7-書く)の操作で保存します。一緒に確定するものは同じトランザクションで呼びます。JSON に固有の加工は、`patch` の前にアプリが行います。cakedome は型の変換と入力の検査を行います。

何が起きたかは `PatchError` で分かります。`Invalid(FieldErrors)`・`Conflict`・`BadRequest(..)`・`Repo(RepoError)` です。`FieldErrors` は `{"title": [{"code": "required", "message": "This field is required"}]}` の形の JSON になり、値のあるエラーには `params`（例: `{"max": 50, "unit": "chars"}`）が付きます。

書けない列の入力は、フックが上書きする予定でも断ります。読み取り専用の列は `read_only`、隠した列は `unknown` です。更新時の `save_patch` は、権限（`save_patch_if` なら条件も）を確かめてから、今の行と同じ値を入力から外します。同じ値だけを送った場合は、その先を何もしません。`before_save`・検証・UPDATE は行わず、`modified` も変わらず、observer も呼びません。コードから `save` で列を明示的に `Set` した場合は、今と同じ値でも書き込みます。

**保存後に行を再取得するとき**　`save_patch`・`update` が返す行は、すべてのフックが終わった時点で読み直したものではありません。
例えば、同じトランザクションで注文の `update` の後に明細の `after_save` が注文の合計金額を別途更新すると、`update` が返した注文の合計金額や `modified` は古いままです。
その日時を次の編集の条件に使うと、ほかの人が編集していなくても競合することがあります。

最新の値が必要な場合は、保存後にアプリ側で `let current = orders.get(saved.id).await?;` として読み直します。
通常の閲覧権限と `before_find` の絞り込みが適用されます。次の編集には、読み直した内容とその `modified` を一緒に使います。

### 人に確かめてから保存する

「同じ名前の顧客がいます。保存しますか」のような確認は、アプリの処理として書きます。トランザクションの中で保存してから調べ、確認が要れば取り消します。保存した後の行を見るので、`before_save` が変えた値でも調べられます。

```rust
enum Added {
    Saved(customers::Model),
    /// Nothing is saved; ask the user, then call again with `confirmed`.
    NeedsConfirmation(&'static str),
}

async fn add_customer(
    ctx: &Context,
    customer: customers::ActiveModel,
    confirmed: bool,
) -> Result<Added, RepoError> {
    let tx = ctx.begin().await?;
    let repo = tx.repo::<CustomersDome>();
    let saved = repo.insert(customer).await?;
    let same_name = repo
        .find()
        .filter(customers::Column::Name.eq(saved.name.as_str()))
        .filter(customers::Column::Id.ne(saved.id))
        .count()
        .await?;
    if same_name > 0 && !confirmed {
        tx.rollback().await?;
        return Ok(Added::NeedsConfirmation("name.duplicate"));
    }
    tx.commit().await?;
    Ok(Added::Saved(saved))
}
```

`tx.repo` で調べると、論理削除した行と `row_access` の外の行は数えません。利用者に見えない行との重なりも知らせるなら、`tx.conn()` で調べます。取り消す保存でも `after_save` と observer は動きます。必ず守る決まりは、確認ではなく `validate` か `unique` に書きます。

## 9. フックと observer

| フック | 呼ばれるとき |
|---|---|
| `before_find` | 行を読む前。条件と並びを足す |
| `before_save` | 権限・対象の行・列・条件を確かめた後、検証の前。書く値を変えるか、`Err(RepoError::Forbidden)` で断る |
| `after_save` | 書き込みの後（トランザクションの中、observer の前） |
| `before_delete` | `row_access(Delete)` の中で行を見つけた後、参照を確かめる前。`Err(RepoError::Forbidden)` で断る |
| `after_delete` | 削除と purge の後（トランザクションの中、observer の前） |

`validate`（すべての保存の業務の決まり）はフックではありませんが、同じ順番の中で呼ばれます。保存は次の順に進みます。

1. `can(Add)` または `can(Edit)`。
2. 更新なら、`row_access(Edit)`・論理削除・`before_find` の中で今の行を読む（無ければ `NotFound`）。
3. 呼び出し元が書く列を `column_access` で確かめる（今と同じ値でも）。
4. `save_if`・`save_patch_if` の条件（偽なら `Conflict`）。
5. `before_save`。
6. `validate`・参照先・一意の確かめ。`before_save` が入れた値も対象。
7. 書き込み。`created`・`modified`・キーは cakedome が入れる。
8. `after_save` と observer。

`before_save` が入れた値には `column_access` を当てません。変更した利用者のような読み取り専用の列も、フックなら入れられます。その値は認証済みの Identity から決め、別の入力の列から写さないでください。更新の主キーか論理削除のフラグを変えると、`ManagedColumn` です。フックが入れた `created`・`modified` は、その値のまま書きます。書く列が無い更新は、5〜8 を何も行いません。検証エラーを直して保存をやり直すと、`before_save` はもう一度呼ばれるので、DB の外への副作用を持たせないでください。

**フックと関連の操作**　行を保存すると、その行のフックだけが呼ばれます。関連の操作は、書いた子や中間テーブルの行のフックと observer を呼び、親のフックは呼びません。

**確定の後**　cakedome は確定の後のフックを持ちません。メールなどの通知は、いちばん外のトランザクションが確定した後にアプリが送ります。通知に失敗しても、確定した保存は取り消せません。監査の記録のように保存と一緒に取り消すべきものは、observer で記録します。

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

フックと observer は、保存のトランザクションの中で動きます。その中で文や保存が失敗すると、フックがエラーを無視しても、保存全体が失敗します。エラーの後も続けたいときは、savepoint の中で実行してください。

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

「誰か」ではない値を、権限のメソッドやフックに渡せます。

```rust
struct RequestInfo {
    locale: String,
}

let ctx = Context::new(identity, db, registry)
    .with_extension(RequestInfo { locale: "ja".into() });
let locale = ctx.extension::<RequestInfo>().map(|r| r.locale.as_str());
```

入れた値は、トランザクションにも引き継ぎます。値は Context を作るときに入れてください。

## 12. 層を作る

`cakedome::layer` には、登録したすべての Entity を扱う汎用の層（名前で Dome を引く JSON の API など）を作るための部品があります。`JsonFor`・contain の木・`load_related`・`read_in`・値の変換などです。0.x の間は変わることがあります。業務コードでは使いません。

### Schema

`repo.schema().build().await?` と `repo.new_schema().build().await?` で、今の Identity で使える項目・関連・権限を `cakedome::schema::Schema` として取得できます。汎用の層では `layer::schema_for_response` で同じ型を組み立てられます。Schema の型は `Serialize` を実装していません。応答の JSON のキー名・型名・入れ子の形はアプリが決めます。

| 項目 | 内容 |
|---|---|
| `entity` | Dome の名前・`display_field`・主キーの種類 |
| `fields` | 読める列と仮想フィールド。`column_type` は SeaORM の `ColumnType` で、文字列の長さと小数の桁も持つ |
| `belongs_to` | `fields` にある外部キーの、使える belongsTo。`contain` に関係なくすべて |
| `relations` | `contain` した hasMany・hasOne・多対多と、子や中間テーブルの Schema |
| `permissions` | 閲覧・追加・編集・削除ができるか |

隠した列、読めない列、使えない関連は出ません。項目の表示名は持たないので、アプリが名前から引きます。同じ外部キーに belongsTo が2つ以上あれば `belongs_to` にすべて並ぶので、どれを選択肢に使うかをアプリが決めます。`binding_key` があるものは、相手を主キー以外の列で指します。

Schema の型は `#[non_exhaustive]` です。`ColumnType` と `RelationSchema` の `match` では、将来追加される種類を `_` で扱います。`RelationSchema` のパターンには、`RelationSchema::HasMany { target, .. }` のように `..` を付けます。

次の例では、アプリが `serde_json = "1"` を使って入力欄の情報を作ります。

```rust
use cakedome::schema::{FieldSchema, Schema};
use sea_orm::entity::prelude::*;
use serde_json::{Value, json};

fn label<'a>(entity: &str, field: &'a str) -> &'a str {
    match (entity, field) {
        ("orders", "title") => "Title",
        ("orders", "customer_id") => "Customer",
        _ => field,
    }
}

fn field_json(schema: &Schema, field: &FieldSchema) -> Result<Value, &'static str> {
    let (kind, max_length) = match &field.column_type {
        ColumnType::String(StringLen::N(max)) => ("string", Some(*max)),
        ColumnType::String(_) | ColumnType::Text => ("text", None),
        ColumnType::Integer | ColumnType::BigInteger => ("integer", None),
        ColumnType::TimestampWithTimeZone => ("datetime", None),
        _ => return Err("unsupported column type"),
    };
    let choices = schema
        .belongs_to
        .iter()
        .find(|b| b.foreign_key == field.name && b.binding_key.is_none())
        .map(|b| b.target.as_str());
    Ok(json!({
        "name": field.name,
        "label": label(&schema.entity.name, &field.name),
        "type": kind,
        "maxLength": max_length,
        "readOnly": field.read_only,
        "required": !field.nullable && !field.read_only,
        "choices": choices,
    }))
}
```
