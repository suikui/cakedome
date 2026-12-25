# cakedome の使い方

[English](guide.md)

アプリで cakedome を使う手順を、順に説明します。例では次の5つの表を使います。

| 表 | 列 | 種類 |
|---|---|---|
| `customers` | `id`・`name`・`email`・`is_active`・`created`・`modified` | 論理削除 |
| `orders` | `id`・`customer_id`・`title`・`is_active`・`created`・`modified` | 論理削除 |
| `order_items` | `id`・`order_id`・`name`・`seq`・`is_active`・`created`・`modified` | 論理削除、並び順あり |
| `master_tags` | `id`・`code`・`name`・`is_active` | マスタ（`is_active` はふつうの列） |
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
12. [Schema](#12-schema)

## 1. 準備

このガイドの例は 0.4 の API を使います。

```toml
[dependencies]
cakedome = "0.4"
sea-orm = { version = "2.0", features = ["macros", "sqlx-mysql", "runtime-tokio-rustls"] }
```

アプリが使う DB ドライバーと非同期ランタイムを SeaORM の側で有効にしてください。よく使う部品は、次の2行で入ります。

```rust
use cakedome::prelude::*;
use sea_orm::entity::prelude::*;
```

MySQL では、分離レベルを READ COMMITTED（PostgreSQL の既定と同じ）にしてください。MySQL の既定のままだと、先に何かを読んだトランザクションには、子や中間テーブルの行がその最初の読み取りの時点の内容に見えます。自分で親をロックした後の `sync` でも、古い一覧を使うことがあります。DB サーバー（`transaction_isolation`）か、接続プールで設定します。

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

文字列のキー（`String` の主キーと、関連で結ぶ文字列の列）は完全一致で比べます。`JP`・`jp`・`JP `（末尾に空白）は、3つの別のキーです。DB の列も、同じように比べて保存する設定にしてください。cakedome は設定を確かめません。`patch` は、どの文字列の列も長さを確かめます。Rust のコードで入れたキーは確かめないので、はみ出した空白を、DB がエラーにせずに切り詰めることがあります。

| DB | 文字列キーの列 |
|---|---|
| MySQL | `VARCHAR`。照合順序は `utf8mb4_0900_bin` |
| PostgreSQL | `varchar`・`text`。DB は UTF-8、照合順序は deterministic（既定のままでよい）。関連で結ぶ2列は、同じ照合順序か、片方が既定 |
| SQLite | `VARCHAR`・`TEXT` など TEXT affinity の型。照合順序は組み込みの `BINARY`（既定）。主キーと一意索引でも同じ |

MySQL と PostgreSQL では、列の長さを Entity の長さ以上にします。DB が `abc` と `ABC` を同じキーとみなす設定だと、`contain` と `load` では、顧客 `ABC` に外部キーが `abc` の注文が付きません（`has` と `with_count` では数えます）。`sync` は、大文字・小文字だけが違う組を外して付け直します。

日時の列の Rust の型は、UTC の時刻を持つ列かどうかで決めます。

| 列 | Entity の型 | JSON |
|---|---|---|
| PostgreSQL の `TIMESTAMPTZ`、MySQL の `TIMESTAMP(6)` か、UTC の時刻を持つ `DATETIME(6)` | `DateTimeUtc` | `2026-10-17T01:02:03.123456Z` |
| PostgreSQL の `TIMESTAMP`、MySQL の `DATETIME(6)` | `DateTime` | `2026-10-17T01:02:03.123456` |

`DateTime` は時差の情報を持たず、どの地域の時刻かは cakedome には分かりません。そのため JSON にも時差を付けず、`patch` は時差の付いた値を断ります。sea-orm-cli は `TIMESTAMPTZ` を `DateTimeWithTimeZone` で書き出します。そのままでは登録で panic するので、`DateTimeUtc` に直してください。登録では DB の列を見ません。PostgreSQL の `TIMESTAMP` の列を `DateTimeUtc` にすると、登録は通りますが、その表の読み取りと保存がすべて `Db` エラーになります。

## 2. テーブルの設定

cakedome は、表や列の名前から何も推測しません。各 Dome が、管理する列を `Dome::initialize` か、`Registry::add` が返す `DomeConfig` で指定します。何も指定しない表には管理する列が無く、`delete` は行を消します。

| 設定 | 意味 |
|---|---|
| `soft_deleted_when_false(列)` | `delete` は Boolean のフラグを false にし、読むのは true の行だけ。`is_active` のように、使用中の行で true になる列に使う |
| `soft_deleted_when_true(列)` | `delete` は Boolean のフラグを true にし、読むのは false の行だけ。`is_deleted` のように、削除済みの行で true になる列に使う |
| `hard_delete()` | `delete` は行を消す（既定） |
| `created_column(列)`・`modified_column(列)` | 追加と更新で cakedome が今の時刻（UTC）を入れる日時の列。コードで値を渡せば、その値を使う |
| `order_column(列)` | 子と中間テーブルの行を読むときの並び順に使う列。数値・名前・日付など、DB が並べられる型ならよい。同じ値の行は主キーの順。書くのはアプリ |

論理削除のフラグの列は `NOT NULL` にしてください。NULL の行は使用中でも削除済みでもないので、`with_deleted` のほかでは読めません。

`soft_deleted_when_false`・`soft_deleted_when_true`・`hard_delete` は、最後の指定が勝ちます。管理する列もそれぞれ最後の指定が勝ち、`hard_delete` の前に指定したフラグはもう管理しません。列が役割に合わなければ、登録のときに panic します。フラグは Boolean、作成・更新日時の列は日時です。並び順の列の型は確かめません。

日時を日本時間などの地域の時刻で持つ表では、`created_column`・`modified_column` を指定しないでください。cakedome が UTC の時刻を入れてしまいます。`before_save` で入れてください。

共通の決まりは関数にして、各 Dome の最初で呼びます。Dome 自身の設定がその後に来るようにするためです。

```rust
fn tracked<E: EntityTrait>(
    e: DomeConfig<'_, E>,
    flag: E::Column,
    created: E::Column,
    modified: E::Column,
) -> DomeConfig<'_, E> {
    e.soft_deleted_when_false(flag)
        .created_column(created)
        .modified_column(modified)
}
```

並び順の列の名前は自由です（`seq` はこの例の決まりです）。並び順の列の無い中間テーブルは並び順を持たず、組は主キーの順に読みます。

**「使用中か」を表すフラグ**（`master_tags.is_active` など）は、ふつうの列です。cakedome は、無効な行も読み、保存で選ばせ、ほかの行と同じように削除します。フラグの意味は、Dome で決めてください。

| したいこと | 書き方 |
|---|---|
| 無効な行を、新しく選べないようにする | 選ぶ側の行か、中間テーブルの行の `validate` で確かめる（[3章](#3-dome) の `OrderTagsDome`） |
| 行を消させない | `can` で、`Action::Delete` に `Ok(false)` を返す |
| 新しい行を有効にする | `default(列, json!(true))` |

**一意索引。** cakedome は索引を作りません。2つのトランザクションが同時に書いても値を1つに保てるのは、DB だけです。次に付けてください。

- hasOne の外部キー
- 多対多の中間テーブルの、2つのキーの組
- `unique` で宣言した組

cakedome は、利用者が読めるエラーを返すために、書く前にこれらを確かめます。`unique` のエラーは、組の先頭の列の名前で返します。利用者に見せない列でも同じです。2つのトランザクションが同時に確かめを通ったときは、索引が後の行を断り、保存は `RepoError::Duplicate` を返します。索引が無ければ、両方の行が残ります。論理削除の表では、この確かめは削除済みの行を数えないので（組にフラグの列を入れる必要はありません）、索引からも除きます。PostgreSQL と SQLite は `CREATE UNIQUE INDEX … ON billings (customer_id) WHERE is_active`、MySQL は `… ON billings ((CASE WHEN is_active THEN customer_id END))` です（削除済みの行で true になるフラグなら `NOT is_deleted`）。削除した行の値を二度と使わせないなら、すべての行に索引を付けます。そのときの保存は `Duplicate` で断られます。

**外部キー制約。** これも cakedome は作りません。親を削除するときに、子が残っているかも調べません（[7章](#7-書く)）。使われている間は消してはいけない親には、外部キーに制約を付けてください。`ON DELETE` は書きません。既定の `NO ACTION` なら、断られた削除は `RepoError::Restricted` になります。`ON DELETE RESTRICT` でも削除は止まりますが、PostgreSQL と SQLite では SeaORM がそのエラーを見分けられず、`Db` エラーのままです。SQLite が制約を確かめるのは `PRAGMA foreign_keys = ON` のときだけです（sqlx は既定で ON にします）。

## 3. Dome

Entity ごとに Dome（`impl Dome`）を書きます。設定・権限・検証・フックをまとめて書きます。誰が何をしてよいかを決める `can` は必ず書きます（[4章](#4-権限)）。ほかのメソッドには既定があります。決まりが同じ表は、次の例の `AppDome` のように1つの Dome を使い回せます。Entity の行は、`ctx.repo::<D>()` が返す `Repo` を通して読み書きします（[6章](#6-読む)）。

```rust
/// Who is asking. The application defines it and sets it on the `Context`.
pub struct AppUser {
    pub id: i64,
    pub admin: bool,
}

fn is_admin(ctx: &Context) -> bool {
    ctx.extension::<AppUser>().is_some_and(|user| user.admin)
}

/// The Dome of a table without rules of its own: users read it and admins write it.
pub struct AppDome<E>(PhantomData<fn() -> E>);

impl<E> AppDome<E> {
    pub(crate) const fn new() -> Self {
        Self(PhantomData)
    }
}

#[async_trait]
impl<E: DomeEntity> Dome for AppDome<E> {
    type Entity = E;

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        let Some(user) = ctx.extension::<AppUser>() else {
            return Ok(false); // not logged in
        };
        Ok(user.admin || action == Action::View)
    }
}

type CustomersDome = AppDome<customers::Entity>;
type OrderItemsDome = AppDome<order_items::Entity>;
type TagsDome = AppDome<master_tags::Entity>;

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
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["customer", "items"]
    }

    async fn validate(
        &self,
        input: &ValidationInput<'_, orders::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        if input.after.title.try_as_ref().is_some_and(|t| t.trim().is_empty()) {
            errors.add("title", "required", "Enter a title");
        }
        Ok(())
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

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.extension::<AppUser>().is_some())
    }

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

    async fn validate(
        &self,
        input: &ValidationInput<'_, setting_order_tags::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        if let Set(tag_id) = input.after.tag_id
            && is_inactive_tag(input.ctx, tag_id).await?
        {
            errors.add("tag_id", "inactive", "This tag is no longer in use");
        }
        Ok(())
    }
}

async fn is_inactive_tag(ctx: &Context, id: i64) -> Result<bool, RepoError> {
    let inactive = ctx
        .repo::<TagsDome>()
        .find()
        .filter(master_tags::Column::Id.eq(id))
        .filter(master_tags::Column::IsActive.eq(false))
        .count()
        .await?;
    Ok(inactive > 0)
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

`filter` と `finder` は読む行を絞り、hasMany・hasOne・多対多の宣言を読み取り専用にします。その宣言を通した操作は、書き込む前に `Usage` エラーになります。書き込むときは、絞り込んだ `bulk_items` とは別に宣言した `items` のように、条件の無い宣言を使います。`sort` は書き込みを制限せず、並び順の列を書くこともありません。

belongsTo の `finder` は、相手を読むときと `belongs_to(A, id).select(相手)` に効きます。保存のときの参照先の確かめには効きません。保存では、相手の Dome を通して利用者が選べる行かだけを、外部キーの列ごとに1回確かめます。すべての保存で守る決まりは `validate` に書きます。`validate` では DB も読めます。関連は、それぞれの Entity の主キーでつなぎます。主キーの列名は問いませんが、1列である必要があります。

**1つの外部キーが指す先は1つ**　外部キーに書き込める宣言（belongsTo のすべてと、`filter` も `finder` も無い hasMany・hasOne・多対多）は、同じ表の同じ列を指すようにします。違えば `Registry::verify` が panic します。1つの Dome に、同じ外部キーの belongsTo が2つ以上あるときは、相手の Dome も同じにします。参照先の確かめが、その Dome の権限を通るためです。同じ相手を、条件を変えて何通りに読んでもかまいません（`customer` と、`finder` で法人に限った `corporate_customer` など）。`filter` か `finder` のある hasMany・hasOne・多対多は読むだけなので、ほかの宣言と外部キーを共有できます（`comments.kind` で分ける、記事のコメントと写真のコメントなど）。

`initialize` で使えるほかの設定:

| メソッド | 用途 |
|---|---|
| `default(列, json)` | 追加のときの固定の既定値。`patch` でも Rust のコードからの追加でも、値の無い列のうち、利用者が書ける列にだけ入る。書けない列は入れないままなので、`before_save` か DB の既定値で補う。主キー・作成日時・更新日時・論理削除のフラグの既定値は使われないので、付けると `Registry::verify` が panic する |
| `hidden(列)` | どの利用者にも見せない列（パスワードのハッシュなど）。行の JSON と Schema に出さず、`patch` は断る。アプリのコードからは読み書きできる |
| `unique([列])` | 一意の確かめ |
| `virtual_field(フィールド, \|f\| f.value(..))` | JSON に出す、行ごとに計算する値（下記） |

```rust
struct NotesDome;

#[async_trait]
impl Dome for NotesDome {
    type Entity = customer_notes::Entity;

    fn initialize(
        e: DomeConfig<'_, customer_notes::Entity>,
    ) -> DomeConfig<'_, customer_notes::Entity> {
        e.created_column(customer_notes::Column::Created)
            .modified_column(customer_notes::Column::Modified)
            .default(customer_notes::Column::Body, json!("(empty)"))
    }

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.extension::<AppUser>().is_some())
    }
}
```

### 仮想フィールド

仮想フィールドは、Dome が JSON にする行ごとに計算する値です（2つの列から作る氏名など）。Rust の型で、JSON の形と Schema での `column_type` が決まります。型は `String`・`i32`・`i64`・`bool`・`NaiveDate`・`DateTime<Utc>`・`NaiveDateTime`・`Decimal` と、それぞれの `Option` です。`Decimal` には `f.decimal(precision, scale)` が要ります。

```rust
impl UsersDome {
    const FULL_NAME: VirtualField<users::Entity, String> = VirtualField::new("full_name");
}

fn full_name<'a>(_ctx: &'a Context, row: &'a users::Model) -> VirtualFuture<'a, String> {
    Box::pin(async move { Ok(format!("{} {}", row.last_name, row.first_name)) })
}

// initialize の中
e.virtual_field(Self::FULL_NAME, |f| f.value(full_name))
```

- `to_json` は、読める仮想フィールドを列の後ろに出します。`contain` の相手と `_joinData` にも出します。行ごとに1回、1つずつ順に計算します。計算の関数の `Err` は、`null` にせず呼び出し元へ返します。
- `ColumnAccess::hide(Self::FULL_NAME)` で列と同じく隠せます。隠したものは計算しません。計算に使う列を隠しても、計算した値は隠れません。両方を隠してください。
- 行によって値を見せるとき（給与は自分の行だけ、など）は、列を `hide` で隠し、`Option` の仮想フィールドで返します。見せない行は `null` になります。

  ```rust
  const OWN_SALARY: VirtualField<users::Entity, Option<i64>> = VirtualField::new("own_salary");

  fn own_salary<'a>(ctx: &'a Context, row: &'a users::Model) -> VirtualFuture<'a, Option<i64>> {
      let own = ctx.extension::<AppUser>().is_some_and(|user| user.id == row.id);
      Box::pin(async move { Ok(if own { row.salary } else { None }) })
  }
  ```

- Schema には計算せずに、`is_virtual` を true にして載せます。`patch` は仮想フィールドを受け付けません（`read_only`。隠したものは `unknown`）。DB には書かず、検索条件と並べ替えには列だけを使えます。
- 計算の関数は非同期で `Context` を受け取るので、DB を読めます。行ごとの問い合わせはまとまりません。一覧では、行に要るものを一度に読んで `with_extension` で `Context` に入れ、関数の中で読んでください。

## 4. 権限

利用者が何をしてよいかは、`Dome` の3つのメソッドで決めます。どれも `&Context` を受け取る非同期のメソッドなので、DB を読めます。cakedome は、利用者・役割・権限を持ちません。アプリの利用者の型を `with_extension` で `Context` に入れ、これらのメソッドとフックの中で `ctx.extension::<AppUser>()` で取り出します。

| メソッド | 既定 | 決めること |
|---|---|---|
| `can(ctx, action)` | 無い（書かないとコンパイルエラー） | その操作をしてよいか |
| `row_access(ctx, action)` | すべての行 | 見る・変える・削除する既存の行（SQL の条件） |
| `column_access(ctx)` | すべての列 | 読める列・書ける列。どの行でも同じ |

これらは、3章と同じ `impl Dome for OrdersDome` の中に書きます。

```rust
    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        let logged_in = ctx.extension::<AppUser>().is_some();
        Ok(logged_in && (action != Action::Delete || is_admin(ctx)))
    }

    async fn row_access(&self, ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        if action == Action::View || is_admin(ctx) {
            return Ok(Condition::all());
        }
        Ok(Condition::all().add(orders::Column::Title.not_like("locked%")))
    }

    async fn column_access(
        &self,
        ctx: &Context,
    ) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        let access = ColumnAccess::all();
        Ok(if is_admin(ctx) {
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

- **ログインしていない人を断るのは `can` の役目です。** cakedome は利用者がいるかを確かめないので、`can` が `Ok(true)` を返すと、その表は誰でも読み書きできます。
- 断るときは、`Err` ではなく `Ok(false)` を返します。`can` は、関連を読んでよいかを決めるときにも呼ばれます。`Ok(false)` ならその関連だけを省きますが、`Err` だと読み取り全体が失敗します。
- `can` が偽なら、DB を読まずに `Forbidden` になります。`row_access` の外の行は `NotFound` です。HTTP の応答で 401 と 403 を分けるときは、アプリの利用者を見て決めます。
- 一覧・件数・1件・関連・集計は、同じ View の条件を使います。追加には既存の行が無いので、`row_access` を使いません。
- 1行ごとの判定は `before_save`・`before_delete` に書き、`Err(RepoError::Forbidden)` を返します（[9章](#9-フックと-observer)）。
- `hide`・`hidden` で隠した列は JSON に出ませんが、`get`・`find` が返す Model には入っています（アプリのコードで使えるように）。リクエストには Model のままではなく、`to_json` で返してください。
- 関連は相手の Dome に従います。相手（多対多なら中間テーブルも）を閲覧でき、belongsTo なら外部キーの列を読めるとき、その関連を使えます。
- `can`・`row_access`・`column_access` の答えは、1つの `Context` と、そこから始めたトランザクションの中で使い回します。トランザクションや savepoint の中で得た答えは、取り消すと捨てます。`with_extension` で作り直します。フックは行ごとに呼びます。
- `ctx.repo::<D>().can(action)` と `.column_access()` で、操作をせずに答えだけを読めます（ボタンを出すかどうか、など）。`can(Edit)` は、特定の行を変えられるかまでは答えません。

権限のメソッドを飛ばす方法はありません。シード・バッチ・ログイン前の照会に多くを許すなら、アプリの利用者の型に印（`batch` など）を持たせ、`can` で許します。その印は信頼できるコードだけで付け、利用者から届いた値では付けないでください。ほかのメソッド・フック・検査は、そのときも効きます。

### `row_access` が効く所

`row_access` は、`can` のすぐ後、行を読む前に呼ばれます。返した条件は、行を読む `SELECT` の `WHERE` に入ります。そのため、範囲の外の行は「無い行」と同じ扱いになります。

| 操作 | 使う条件 | 範囲の外の行 |
|---|---|---|
| `find`・`count`・`get` | `View` | 結果に入らない。`get` は `NotFound` |
| `update`・`update_if`・`touch`・`select`・`clear` | `Edit` | `NotFound` |
| `delete`・`purge`・`restore` | `Delete` | `NotFound` |
| `insert` | 使わない（行がまだ無いため） | |
| 関連で読む行 | その行の Dome の `View` | 結果に入らない |
| 保存で書く外部キーの参照先 | 参照先の Dome の `View` | `invalid_ref` |

- **条件は操作ごとに別々です。** `View` だけを絞ると、一覧に出ない行も、主キーを指定すれば変更・削除できます。同じ範囲にするなら、`action` で分けずに同じ条件を返してください。

  ```rust
  // `owner_id` の列がある表の例
  async fn row_access(&self, ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
      let Some(user) = ctx.extension::<AppUser>() else {
          return Err(RepoError::Forbidden); // 先に `can` が断るので、ここには来ない
      };
      Ok(Condition::all().add(Column::OwnerId.eq(user.id)))
  }
  ```

- **確かめるのは、変える前の行だけです。** 自分の注文を変えられる利用者は、担当をほかの人に変えることもできます（変えた後は、自分では触れなくなります）。止めるなら、`before_save` で断るか、その列を `read_only` にします。
- `UPDATE` の文そのものには、`row_access` の条件は付きません。読んだ後に別の接続がその行を範囲の外へ動かしても、更新は通ります。困るときは、先に行をロックしてください（[7章](#7-書く)）。

### 条件を書く場所

行を絞る場所は4つあります。誰のための、何の条件かで選びます。

| 条件 | 書く場所 | 効く範囲 |
|---|---|---|
| 人によって違う（権限） | `row_access` | その表の読み書きすべて |
| 誰でも、いつでも同じ | `before_find` | その表を読むときすべてと、更新・削除の前に行を読むとき |
| ある関連で読むときだけ | 関連の `filter`。利用者や DB の値で変わるなら `finder` | その関連だけ |
| この画面だけ | 呼ぶ所の `find().filter(..)` | その問い合わせだけ |

```rust
use cakedome::association::{FinderFuture, LoadQuery};
use cakedome::repo::{FindOptions, FindQuery};

// 誰でも同じ: 古いシステムの注文は使わない。新しい注文から並べる。
async fn before_find(
    &self,
    _ctx: &Context,
    query: &mut FindQuery<orders::Entity>,
    _options: &FindOptions,
    _primary: bool,
) -> Result<(), RepoError> {
    query.filter(orders::Column::Title.not_like("legacy%"));
    query.order_by_desc(orders::Column::Created);
    Ok(())
}

// 1つの関連だけ: 先頭の3件の明細と、この利用者に見せる明細。
pub const FIRST_ITEMS: HasManyOf<Self, OrderItemsDome> =
    HasManyOf::new("first_items", order_items::Column::OrderId).filter(first_items);
pub const SHOWN_ITEMS: HasManyOf<Self, OrderItemsDome> =
    HasManyOf::new("shown_items", order_items::Column::OrderId).finder(shown_items);

fn first_items() -> Condition {
    Condition::all().add(order_items::Column::Seq.lte(3))
}

fn shown_items(
    ctx: &Context,
    query: LoadQuery<OrderItemsDome>,
) -> FinderFuture<'_, OrderItemsDome> {
    Box::pin(async move {
        Ok(if is_admin(ctx) {
            query
        } else {
            query.filter(order_items::Column::Name.not_like("internal%"))
        })
    })
}

// 1つの画面だけ: まだ締めていない注文。
let open = orders
    .find()
    .filter(orders::Column::Title.not_like("closed%"))
    .all()
    .await?;
```

- 1つの画面だけの条件を `before_find` に書かないでください。外れた行は、更新も削除もできなくなります（`NotFound`）。
- `before_find` で付けた並び順は、呼び出し元が指定した並び順の後に付きます。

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
    .default(master_tags::Column::IsActive, json!(true));
registry.add(OrdersDome);
registry.add(NotesDome);
registry.observe(AuditLog);
registry.set_messages(&[("required", "必須です"), ("max_length", "{max} 文字以内")]);
registry.verify();
let registry = Arc::new(registry);
```

`verify()` は、関連の相手が登録されていない、外部キーの型が合わない、などの誤りで panic します。

リクエストごとに、利用者を入れた `Context` を作ります。

```rust
let ctx = Context::new(db.clone(), registry.clone())
    .with_extension(AppUser { id: 1, admin: true });
```

登録した Dome 名で関連を調べるには `registry.associations("orders")`、名前で一つ選ぶには `registry.association("orders", "items")` を使います。`registry.metas_in_order()` は、登録した Dome をすべて列挙します。これらは登録情報です。外部への公開時には別途権限を確認してください。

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
let latest = orders
    .find()
    .order_by_desc(orders::Column::Created)
    .first()
    .await?; // Option<orders::Model>
let n = orders.find().count().await?;
```

列は、その列と同じ型の値と比べてください。PostgreSQL では、`i64` の列に `Id.eq(3)` ではなく `Id.eq(3_i64)` と書きます。`3` は `i32` になり、接続がその型で SQL を準備するため、後で同じ SQL に `i64` を渡した読み取りが `incorrect binary data format` で失敗することがあります。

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

- 論理削除した行は、下のように指定しなければ読みません。関連の相手も、相手の Dome の権限の判定を通ります。
- `to_json` は、この利用者が読める列だけを出します。関連の相手も、単独で読んだときと同じ列を出します（明細の `order_id` なども）。要らない列は `column_access` か `hidden` で隠すか、アプリで取り除いてください。
- `filter`・`order_by_desc`・`limit` などは、`contain` の前にも後にも書けます。どちらもこの表の行に効きます。`count` は `limit` と `offset` を使いません。
- `first` は1行だけ読みます（`contain` の後でも使えます）。並びを指定してください。指定しなければ、どの行が返るかは決まりません。
- `get_detail(id)` は、`Dome::default_contain` が返す関連を付けて1件を読みます。`find().contain_default()` も同じ経路を使います。`get` と `find().all()` は関連を読みません。

注文の一覧を顧客名の順に並べるときのように、belongsTo・hasOne の相手の列で並べるとき:

```rust
let by_customer = orders
    .find()
    .order_by_related(OrdersDome::CUSTOMER, customers::Column::Name, sea_orm::Order::Asc)
    .order_by_desc(orders::Column::Id)
    .limit(20)
    .all()
    .await?;
```

行は減りません。相手の無い行と、利用者が相手を読めない行は、NULL として並びます。NULL を許す列と同じで、昇順なら PostgreSQL は最後、MySQL と SQLite は最初です。関連を使えない利用者には `Forbidden` を返します。hasMany と多対多は、並べる相手が1つに決まらないので、コンパイルが通りません。

DB は、`limit` を付けても、条件に合うすべての行の相手を調べます。そのため、自分の列で並べるより時間がかかります。長い一覧は `filter` で絞り、関連が結ぶ相手側の列（hasOne の外部キー、belongsTo の `binding_key` の列）に索引を付けてください。主キーには初めから索引があります。

ゴミ箱の画面のように、削除した行を見せるとき:

```rust
let trash = orders.find().only_deleted().all().await?; // 削除済みだけ
let all = orders.find().with_deleted().all().await?; // 削除済みも含める
```

どちらでも `can(View)`・`row_access(View)`・`before_find` は付きます。効くのはこの表の行だけで、`contain` した行、数えた行、絞り込みに使う関連の行は、削除済みを除いたままです。行の JSON に論理削除のフラグは出ないので、削除済みの印を付けるときは Model の列を見てください。論理削除でない表で使うと、実行したときにエラーになります。行を戻すには、[7章](#7-書く)の `restore` を使います。

`contain` と `contain_default` は、その関連を使えない利用者のときに動きが違います（[4章](#4-権限)）。その利用者にも画面を出してよいかで選びます。

| 画面 | 顧客を見られない利用者 | 使うもの |
|---|---|---|
| 請求書の印刷（顧客が無いと成り立たない） | 注文を読む前に `Forbidden` になる | `contain` |
| 倉庫の担当者も見る注文の一覧 | 顧客を除いた注文が返る | `contain_default`（1件なら `get_detail`） |

管理者ではどちらも同じ結果になるので、権限の少ない利用者でも試してください。省かれた関連の `related` は `Err(NotLoaded)` です。`expect` で受けずに、省かれた場合の処理を書いてください。`to_json` にはその関連のキーが出ません。`row_access` の外の相手は、どちらでもエラーにならず、結果に入らないだけです（belongsTo は `None`）。

`default_contain` は `Context` を受け取るので、画面ごとに読む関連を選べます。経路の深さに上限はありません。cakedome は経路を使うたびに各段を登録した関連と照合し（空の段や登録の無い名前は `Usage`）、利用者が使えない段から先は読みません。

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
    .insert(orders::ActiveModel {
        customer_id: Set(customer.id),
        title: Set("First".into()),
        ..Default::default()
    })
    .await?;
```

`insert(am)` は行を追加します。主キーを自分で決めた行も `insert` です（文字列の主キーがもう使われていれば `unique` のエラー）。`update(id, changes)` は既にある行を変えます。`changes` の主キーは、入れないか同じ値にします。違う値は `ManagedColumn`、行が無いか範囲の外なら `NotFound` です。追加が更新に変わることは無いので、追加のつもりで既存の行を上書きすることはありません。

どちらも、権限を確かめ、`before_save` を呼び、書く値で `validate`・一意と参照先の確かめを行い、`after_save` を呼びます。`created`・`modified`・有効フラグは cakedome が入れます。自分で入れた `created`・`modified` は、今の時刻の代わりにその値で保存します（古いデータの移行など。マイクロ秒より細かい部分は切り捨てます）。有効フラグを入れると `ManagedColumn` です。エラーは `RepoError` で、`Validation(errors)`・`Forbidden`・`NotFound`・`Duplicate` などです（[エラー](#エラー)）。

**更新は、今の行と違う値だけを書きます。** `update`・`update_if` と関連の操作のどれでも同じです。入れた列をすべて列の権限で確かめてから（同じ値の列も）、今の行と同じ値を外します。違う列が無ければ、`before_save`・検証・UPDATE・`after_save`・observer のどれも行わず、`modified` も変わりません。更新日時だけを進めるときは `touch(id)` を呼びます。

主キーを指定して追加する場合も含め、追加専用の操作は `insert(am)` です。更新専用の `update(id, changes)` では、変更データの主キーは省略するか、同じ値を指定します。違う値は `ManagedColumn`、該当行がない場合や編集範囲外は `NotFound` になります。

関連: `insert` と `update` は、その行だけを書きます。子・中間テーブルの行・belongsTo の外部キーは、アプリが呼ぶ操作で書きます。操作は1つずつ別のトランザクションで動きます。まとめるときは、トランザクションの Repo で呼びます。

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
- 子や中間テーブルの行の操作に要るのは、親の閲覧だけです（`can(View)` と、`row_access(View)` の中の親。満たさなければ `Forbidden`・`NotFound`）。親は読むだけで、書くこともロックすることもしません。親の Edit・保存のフック・`modified` は関わりません。親も変えるときは、同じトランザクションで親の `update`・`update_if`・`touch` を呼びます。
- 「確定した注文には明細を足せない」のような決まりはアプリが書きます。親のフックは呼ばれないので、明細の Dome の `before_save` かサービスで注文を確かめます。
- 子の外部キーと、中間テーブルの行の2つのキーは、cakedome が親から入れます。自分で入れると `ManagedColumn` です。別の親の子は `NotFound`、選べない相手は `invalid_ref` になります。子や中間テーブルの Dome の `before_save` は、そのキーを変えられます。そのときは、変えた値で検証して保存します。
- 行を別の親へ動かせないようにするには、子か中間テーブルの Dome の `column_access` で、外部キーを `read_only` にします。`insert`・`attach`・`sync` は、それでも外部キーを入れられます。`nullify` は、belongsTo の `select`・`clear` と同じく `Forbidden` です。
- 子と中間テーブルの行は、それぞれの Repo を通して書きます。その Dome の権限・列の権限・検証・フック・observer が働きます。
- belongsTo の `select`・`clear` は、`update` と同じく、外部キーを持つ行をその行の Edit の権限と列の権限で更新します。相手の行は変えません。
- `nullify` は子を残し、外部キーを NULL にします。NULL を許さない列なら `required` のエラーで、代わりに子を削除することはしません。
- `delete_all`・`detach_all`・`sync` は、親のすべての行が利用者に見えるときだけ動きます（見えなければ、何も変える前に `Forbidden`）。`detach_all` は、相手が論理削除済みや存在しない中間テーブルの行も外します。対象は始めに決めた行です。前の行のフックが後の行を関連から外していれば `Usage`、消していれば `NotFound` です。フックが足した行は残ります。
- `attach`・`detach`・`sync` に同じ ID を2回渡すと、1回とみなします。
- `attach`・`sync` は、相手を選べるかを、中間テーブルの行を書く前にまとめて確かめます。中間テーブルの行のフックが途中で相手を論理削除しても、その相手は付きます。
- 1行の操作（`insert`・`update`・`update_join`）のエラーは、列名をキーにした `Validation` です。`attach`・`sync` の入力ごとのエラーは `RepoError::IndexedValidation` で、渡した ID の位置（2回渡した ID は最初の位置）と、中間テーブルの行なら列を持ちます。`tags.1._joinData.note` のようなフォームの項目名は、アプリが組み立てます。関連全体のエラーは、関連名をキーにした `Validation` のままです。
- 子の並び順を変えるときは、アプリが並び順の列を更新します。宣言した `order_column` は、読むときの既定の順に使います。

トランザクションと条件付きの保存:

```rust
let tx = ctx.begin().await?;
let current = tx.repo::<OrdersDome>().get(order.id).await?;
let changes = orders::ActiveModel {
    title: Set("Second".into()),
    ..Default::default()
};
tx.repo::<OrdersDome>()
    .update_if(order.id, changes, orders::Column::Modified.eq(current.modified))
    .await?; // Conflict if someone saved in between
tx.commit().await?;
```

`update_if(id, changes, 条件)` は、行が条件を満たすときだけ更新します。ふだんの権限・`row_access`・列の権限を確かめた後、`before_save` の前に条件を確かめ、書くときにも `UPDATE` の `WHERE` でもう一度確かめます。条件が偽なら `Conflict` で、何も変えません。1回目の確かめは、もう古くなっている保存を、フックや検証の前に断るためのものです。`before_save` が呼ばれた後に `Conflict` になるのは、2回の確かめの間に条件が成り立たなくなったときです（別の接続か、自分のフックがその行を書き換えた）。`update` は条件を確かめません。

何を防げるかは、条件によって違います。

- **ほかの人の保存を上書きしない**: 保存のたびに変わる値を条件にします。バージョンの列（`Column::Version.eq(読んだ値)`。次の番号は `changes` に入れる）か、DB から読んだ `modified` です。同じ値を読んだ2つの保存は、片方が `Conflict` になります。ただし、その行の列に違う値が1つも無ければ、`update_if` は条件を確かめるだけで何も書かず、同時の保存を防げません。明細だけを変えるときは、下の手順を使ってください。
- **業務の条件**（`Column::Status.eq("draft")` など）: 条件に合わなくなった行を変えないだけです。どちらも下書きのままにする2つの保存は、両方とも成功し、後の方が上書きします。

いくつかの条件は `Condition::all()` でまとめます。

**明細だけを変える保存**では、先に注文をロックし、ロックした行の `modified` を比べます。最後に `touch` で `modified` を進めます。`update_if` の後に `touch` を呼ぶだけでは、同じ `modified` を読んだ2人の保存が両方とも成功し、後の方が上書きします。

```rust
let tx = ctx.begin().await?;
let in_tx = tx.repo::<OrdersDome>();
let locked = in_tx
    .find()
    .filter(orders::Column::Id.eq(order_id))
    .lock_exclusive()
    .all()
    .await?;
let current = locked.first().ok_or(RepoError::NotFound)?;
if current.modified != read_at {
    return Err(RepoError::Conflict);
}
in_tx.has_many(OrdersDome::ITEMS, order_id).insert(item).await?;
in_tx.touch(order_id).await?;
tx.commit().await?;
```

バージョンの列があれば、ロックの代わりに、毎回 `changes` に次の番号を入れて `update_if` を呼ぶ方法もあります。番号は必ず変わるので、書くときにも条件が確かめられます。

MySQL では、更新する表そのものを副問い合わせで読む条件は、`Db` エラー（1093）になります。例えば「この顧客に、ほかに未払いの注文が無い」です。このような決まりは `validate` で確かめてください。また、SQLx が「条件に合った行の数」を返す既定の設定のまま使ってください（`found_rows(false)` にしない）。

**cakedome は自分から行をロックしません。必要な所で、自分でロックしてください。** cakedome は、`row_access` の中の行を読み、フックを呼び、主キーで行を書きます。その間に別の接続が行を変えることがあります。それで困る所では、トランザクションの最初に、`find().lock_exclusive()`（`SELECT … FOR UPDATE`）で行を読んでください。ほかのトランザクションの変更は、このトランザクションが終わるまで待ちます。

```rust
let tx = ctx.begin().await?;
let in_tx = tx.repo::<OrdersDome>();
let locked = in_tx
    .find()
    .filter(orders::Column::Id.eq(order.id))
    .lock_exclusive()
    .all()
    .await?;
if locked.is_empty() {
    return Err(RepoError::NotFound); // 何もロックしていない
}
in_tx.update(order.id, changes).await?;
tx.commit().await?;
```

フックの中でロックすると、すべての保存で決まりを守れます。フックに渡される `ctx` は保存と同じトランザクションの中なので、ロックはそれが終わるまで続きます。

```rust
// OrdersDome の中。before_delete でも、渡された行で同じように書けます
async fn before_save(
    &self,
    ctx: &Context,
    _am: &mut orders::ActiveModel,
    _mode: WriteMode,
    before: Option<&orders::Model>,
) -> Result<(), RepoError> {
    let Some(before) = before else {
        return Ok(()); // 新しい注文
    };
    let rows = ctx
        .repo::<OrdersDome>()
        .find()
        .filter(orders::Column::Id.eq(before.id))
        .lock_exclusive()
        .all()
        .await?;
    match rows.first() {
        Some(order) if !order.title.starts_with("closed") => Ok(()),
        _ => Err(RepoError::Forbidden),
    }
}
```

- ここで読んだ行で判断してください。フックに渡される `before` は、ロックする前に読んだ行です。
- `find` には `can(View)` と `row_access(View)` がかかります。利用者に見えない行は返らず、**ロックもされません**。それでも `row_access(Edit)` の中なら更新はできるので、行が返ったことを必ず確かめてください。利用者に見えない行をロックするときは、`ctx.conn()` で読みます。
- PostgreSQL は、DB のロールがその表の少なくとも1列に `UPDATE` 権限を持たないと、ロックを拒否します。
- SQLite には行のロックが無く、`lock_exclusive` は何もロックしません。読んでから書くトランザクションは `begin_immediate`（下記）で始めてください。

ロックしないと、別のトランザクションが同時に動いたときに、次のことが起こりえます。

- `row_access` の外に出たばかりの行の更新が通る。行が削除されていれば（論理削除でも）`NotFound`。
- フックと observer に渡る「変更前の行」が古い。更新が、別のトランザクションが変えたばかりの値を「今と同じ」と見て書かない（`update`・`select`・子の `update` など）。`update_if` で、保存のたびに変わる値（バージョンなど）を条件にするか、先にロックすれば防げます。「下書きの間だけ」のような条件では、変わった後の行も条件に合えば防げません。
- `before_delete` で数えた後に子が増える。子を足している間に、親が論理削除される。外部キー制約が止めるのは、行を消す削除だけです。
- 同じ親への2つの `sync` の結果が混ざる。

順番に動かしたいときは、それぞれのトランザクションの最初の読み取りで、親をロックしてください。MySQL では、次の点にも気を付けてください。

- 先に何かを読んだトランザクションの中の操作には、行が、その最初の読み取りの時点の内容に見えます。READ COMMITTED（[準備](#1-準備)）なら、最新の内容に見えます。
- 外部キー制約があると、「子を足してから同じ親を更新する」トランザクションが2つ重なったときに、デッドロックになります。先に親をロックすれば避けられます。

`commit` せずに `Transaction` を捨てると、取り消されます。保存・削除・`touch`・関連の操作は、呼んだトランザクションに加わります。トランザクションの外では、1つずつ別のトランザクションで動きます。入れ子の `begin` は savepoint を開きます。

**中で何かが失敗したトランザクションは、取り消すしかありません。** 文が失敗する（`ctx.conn()` で直接流した文も）、書き込みが `Err` を返す（検証エラーや `Conflict` も）、またはそのどちらかが途中で打ち切られると、そのトランザクションの後の読み書き・`begin`・`commit` はすべてエラーになります。ふつうは `?` で抜ければ、トランザクションが捨てられて取り消されます。デッドロックのときは、トランザクションを最初からやり直してください。コードの間違いのために始まる前に断られた書き込み（`Usage` と、渡した列の `ManagedColumn`）は、トランザクションに影響しません。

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

| メソッド | `SoftDelete` | `HardDelete` |
|---|---|---|
| `delete(id)` | フラグを false にする | 行を消す |
| `purge(id)` | 行を消す（論理削除した行も） | 行を消す |
| `restore(id)` | 削除した行のフラグを true に戻す | エラー |

`delete` と `purge` は、`can(Delete)`・`row_access(Delete)`・`before_find` を確かめ、`before_delete` を呼び、削除して `after_delete` を呼びます。子や中間テーブルの行は変えません。**残っているかも調べません。**

| したいこと | 方法 |
|---|---|
| 使われている行を消させない | DB に外部キー制約を付ける（[2章](#2-テーブルの設定)）。断られた削除は `RepoError::Restricted` になる |
| 子が残っている親を論理削除させない | `before_delete` で数えてエラーを返す。行は残るので、論理削除は制約では止まらない |
| 子も一緒に消す | 同じトランザクションで先に外す（下記） |

```rust
async fn before_delete(&self, ctx: &Context, order: &orders::Model) -> Result<(), RepoError> {
    let items = order_items::Entity::find()
        .filter(order_items::Column::OrderId.eq(order.id))
        .filter(order_items::Column::IsActive.eq(true))
        .count(&ctx.conn())
        .await?;
    if items > 0 {
        return Err(RepoError::Restricted);
    }
    Ok(())
}
```

この数え方には、利用者に見えない明細も入ります（`ctx.repo` で数えると入りません）。明細は論理削除の表なので、削除済みの行は条件で除きます。除かないと、`delete_all` で明細を消した後も親を削除できません。数えた直後に、別のトランザクションが明細を足すことはあります。それで困るなら、この削除の前と、明細を足す所の両方で、先に注文をロックしてください。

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

`restore(id)` は、論理削除した行を戻して返します。

```rust
let order = orders.restore(42).await?;
```

- 権限は `delete` と同じです。注文を消せる人は、戻すこともできます。削除されていない行は `NotFound` です。同時に2回戻しても、成功するのは1回だけで、もう一方は `NotFound` です（`delete` も同じ）。
- 主キーが外部キーを兼ねる hasOne の行は、削除した後も主キーが使われたままなので、`insert` で足し直せません。`restore` で戻してください。
- 消している間に、`unique` の値（注文のコードなど）を別の行が使っていれば、コード `unique` の `Validation` になり、行は削除されたままです。
- `before_restore` と `after_restore` を呼びます。保存のフック、`validate`、参照先の確かめは動きません（ほかの列は変わらないため）。`after_delete` で注文の在庫を戻しているなら、`after_restore` でもう一度引き当ててください。
- 子は戻しません（`delete` も子を消さないため）。アプリが一緒に消したのなら、同じトランザクションで戻してください。どの子を親と一緒に消したかは残らないので、先に消した子と区別するなら、アプリで印を残します。

### エラー

| `RepoError` | 起きたこと | ふつうの応答 |
|---|---|---|
| `Validation`・`IndexedValidation` | 入力を断った | 422 とエラーの中身 |
| `Forbidden` | この利用者には許されていない | 403 |
| `NotFound` | 行が無い、削除済み、利用者の範囲の外 | 404 |
| `Conflict`・`Duplicate`・`Restricted` | `update_if` の条件が偽、一意索引が値を断った、行がまだ使われている | 409 |
| `App` | フックが返した、アプリのエラー | アプリが決める |
| `Db` | DB が文を断った、DB につながらない | 500 |
| `Usage`・`NotRegistered`・`ManagedColumn`・`BeforeFindReentered` | アプリの間違い。同じ関連を2回 `contain` した、登録していない宣言を使った、など。利用者の入力では起きない | 500。コードを直す |

`RepoError` の値は増えることがあるので、`match` の最後に `_` を書いてください。

フックがアプリの都合で失敗したときは、`RepoError::app` で返します。ほかのエラーと同じく書き込みは取り消され、呼び出し元は元の値を受け取れます。

```rust
// before_save の中
stock_client.reserve(sku, 3).await.map_err(RepoError::app)?;

// 呼び出し元
match orders.insert(am).await {
    Err(RepoError::App(error)) if error.is::<StockError>() => { /* 在庫サービスの失敗 */ }
    other => { /* … */ }
}
```

`RepoError::app` には文字列も渡せます。利用者が入力を直せば済むものは、`Validation` で返してください。

## 8. リクエストの値を保存する

`patch` は、1行分の列の名前と値（`serde_json::Map`）を、1段目の検証をしながら ActiveModel にします。保存はしません。追加は `insert`、更新は `update` で保存します。

```rust
let mut columns = Map::new();
columns.insert("title".into(), json!("Third"));
let am = orders.patch(Some(order.id), &columns).await?; // コードで `am` の列を足しても、変えてもよい
let saved = orders.update(order.id, am).await?;
```

`None` は追加、`Some(id)` は更新です。更新では、主キーを列に含めません（`patch` が `am` に入れます）。送らなかった列はそのまま残り、`null` は NULL にします。

行が変わっていないときだけ保存するには、`update_if` に条件を渡します。偽なら `Conflict` を返します。行は読み直しません。

```rust
let am = orders.patch(Some(order.id), &columns).await?;
let saved = orders
    .update_if(order.id, am, orders::Column::Modified.eq(read_at))
    .await?;
```

**キーはすべて列の名前です。** 値がどんな形でも、関連や指定とはみなしません。リクエストは、呼ぶ前にアプリが分けます。`patch` には行の列だけを渡し、読んだときの更新日時は `update_if` の条件にします。関連は、行の保存の後に [7章](#7-書く)の操作で保存します。一緒に確定するものは同じトランザクションで呼びます。関連の名前や、列に無い名前は `unknown`、`modified` は `read_only` の項目エラーになるので、送られた値が黙って捨てられることはありません。

年が（UTC で）1〜9999 の外にある日付・日時、うるう秒の `23:59:60`、NUL 文字を含む文字列・JSON は、保存できない DB があるため `type` のエラーになります。Rust の `Decimal` に入らない桁数（28桁ほどまで）の小数も、丸めずに `type` のエラーにします。Rust のコードで入れた値には、この確かめは働きません。

空文字は、NULL を許す列でも、そのまま空文字で保存します。`required` になるのは、値が無いか null のときだけです。空の件名を断るなら、`OrdersDome` のように `validate` に書いてください（[3章](#3-dome)）。空欄を空文字で送る画面で、その列を NULL にしたいときは、`patch` を呼ぶ前に null に変えてください。`unique` に入れた任意のメールアドレスや、「選択なし」を選べる任意の外部キーなどです。外部キーの空文字は、文字列のキーなら `invalid_ref`、ほかの型なら `type` のエラーになります。

列より長い文字列は `max_length` のエラーになります。`Text` の列の上限は、MySQL では 65,535 バイトで、PostgreSQL と SQLite にはありません。MySQL のもっと長い型は、sea-orm-cli が書き出すとおり、Entity に型の名前を書いてください。`#[sea_orm(column_type = "custom(\"MEDIUMTEXT\")")]` のほか、`LONGTEXT` と `TINYTEXT` が使えます。上限はその型のものになります。

`patch` のエラーは、`insert` と同じ `RepoError` です。断った入力は `Validation(FieldErrors)` になります。`FieldErrors` は `{"title": [{"code": "required", "message": "This field is required"}]}` の形の JSON になり、値のあるエラーには `params`（例: `{"max": 50, "unit": "chars"}`）が付きます。

**リクエストの値から子を足すとき**　hasMany・hasOne の `insert` は、外部キーを自分で入れます。子の Dome で外部キーを `read_only` にしてください。`patch` は外部キーを求めなくなり、リクエストに入っていれば断ります。

```rust
// 明細の Dome の中
async fn column_access(
    &self,
    _ctx: &Context,
) -> Result<ColumnAccess<order_items::Entity>, RepoError> {
    Ok(ColumnAccess::all().read_only(order_items::Column::OrderId))
}

// リクエストを保存する所
let am = ctx.repo::<OrderItemsDome>().patch(None, &columns).await?; // `order_id` は入れない
let item = orders.has_many(OrdersDome::ITEMS, order.id).insert(am).await?;
```

利用者が外部キーを書ける場合、`patch` はその値を必須にします（NULL を許す列を除く）。それを関連の `insert` に渡すと `ManagedColumn` になります。このような行は、子の Repo（`ctx.repo::<OrderItemsDome>()`）で保存し、親への belongsTo を子の Dome に宣言してください。保存のときに親を確かめます。

書けない列の入力は、フックが上書きする予定でも断ります。読み取り専用の列は `read_only`、隠した列は `unknown` です。フォームが今と同じ値だけを送った場合、更新は何も書きません（[7章](#7-書く)）。

**保存後に行を再取得するとき**　`insert`・`update`・`update_if` が返す行は、すべてのフックが終わった時点で読み直したものではありません。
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
| `before_delete` | `row_access(Delete)` の中で行を見つけた後。`Err(RepoError::Forbidden)` で断る。まだ使われているときは `Restricted` |
| `after_delete` | 削除と purge の後（トランザクションの中、observer の前） |
| `before_restore` | `row_access(Delete)` の中で、削除した行を見つけた後。`Err(RepoError::Forbidden)` で断る |
| `after_restore` | 行を戻した後（トランザクションの中、observer の前） |

`validate`（すべての保存の業務の決まり）はフックではありませんが、同じ順番の中で呼ばれます。保存は、論理削除のフラグを渡されていれば、利用者が誰でも最初に `ManagedColumn` で断ります。その後は次の順に進みます。

1. `can(Add)` または `can(Edit)`。
2. 更新なら、`row_access(Edit)`・論理削除・`before_find` の中で今の行を読む（無ければ `NotFound`）。
3. 呼び出し元が書く列を `column_access` で確かめる（今と同じ値でも）。
4. `update_if` の条件（偽なら `Conflict`）。更新で、どの値も今の行と同じなら、ここで終わる。
5. `before_save`。
6. `validate`・参照先・一意の確かめ。`before_save` が入れた値も対象。
7. 書き込み。`created`・`modified`・キーは cakedome が入れる。更新では、4 の条件をもう一度確かめる。
8. `after_save` と observer。

**値を変えるのは `before_save`、確かめるのは `validate` です。** どちらでも DB を読めます。`validate` が足したエラーは、一意と参照先の確かめのエラーと一緒に返るので、利用者は一度に全部を直せます。`before_save` が `Err` を返すと、保存はそこで終わり、ほかのエラーは分かりません。`validate` の `Err` は、入力の誤りではない失敗（DB が読めないなど）のためのもので、そのまま呼び出し元へ返ります。

**更新の `before_save` と `validate` には、行の全部の列が渡ります。** 値が変わる列は `Set`、ほかの列は今の値の入った `Unchanged` です（呼び出し元が入れなかった列も）。値を使うときは、両方を受け取る `try_as_ref` で読みます。`Set` だけを見るのは、その列が変わるかを知りたいときです。

```rust
// quantity・price・amount の列を持つ明細の before_save の中
if let (Some(quantity), Some(price)) = (am.quantity.try_as_ref(), am.price.try_as_ref()) {
    am.amount = Set(quantity * price); // 単価だけが変わるときも計算する
}
```

ここで `Set` の列だけを見ると、単価だけが変わったときに金額が古いまま残ります。`validate` で `try_as_ref` を使うと、元の値が決まりに合わない行は、どの列を変えても断られます。新しい値だけを確かめるなら、`Set` の列だけを見てください。

`before_save` が入れた値には `column_access` を当てません。変更した利用者のような読み取り専用の列も、フックなら入れられます。その値は `Context` に入れた利用者から決め、別の入力の列から写さないでください。更新の主キーか論理削除のフラグを変えると、`ManagedColumn` です。呼び出し元かフックが入れた `created`・`modified` は、その値のまま書きます。書く列が無い更新は、5〜8 を何も行いません。検証エラーを直して保存をやり直すと、`before_save` はもう一度呼ばれるので、DB の外への副作用を持たせないでください。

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

記録しない Entity があれば、`change.table`（Dome の名前。既定では表の名前）を見て、先に返します。例: `if change.table == "sessions" { return Ok(()); }`

`change.kind` は `Add`・`Edit`・`Delete`（purge も）・`Restore` です。`change.before` と `change.after` に、行が JSON で入ります。追加と `restore` に `before` は無く、削除に `after` はありません。`hidden` の列は入りません（パスワードなどを記録に残さないため）。そのため、隠した列だけが変わったときは、2つが同じ内容になります。その変更も記録するなら、すべての列を持つ変更前と変更後の行を受け取る `after_save` で比べてください。observer の中では SeaORM で直接書いてください。Repo を通して書くと、その書き込みでもう一度 observer が呼ばれます。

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

利用者のほかにも、リクエストの値を権限のメソッドやフックに渡せます。

```rust
struct RequestInfo {
    locale: String,
}

let ctx = Context::new(db, registry)
    .with_extension(user)
    .with_extension(RequestInfo { locale: "ja".into() });
let locale = ctx.extension::<RequestInfo>().map(|r| r.locale.as_str());
```

入れた値は、トランザクションにも引き継ぎます。値は Context を作るときに入れてください。同じ型の値を入れると、前の値を置き換えます。

## 12. Schema

`repo.schema().await?` で、1つの Entity の項目・外部キー・関連・権限を、今の利用者に合わせた `cakedome::schema::Schema` として取得できます。閲覧・追加・編集のどれかができる利用者に返し、どれもできなければ `Forbidden` です。行は読みません。一覧・追加・編集のどの画面でも同じものを返します。Schema の型は `Serialize` を実装していません。応答の JSON のキー名・型名・表示名はアプリが決めます。

| 項目 | 内容 |
|---|---|
| `entity` | Dome の名前と主キーの種類。主キーの列が `fields` に出るときは、その列名も |
| `fields` | 読める列と、その後に仮想フィールド。`column_type` は SeaORM の `ColumnType` で、文字列の長さと小数の桁も持つ |
| `foreign_keys` | 保存のときに参照先を確かめる列。1列に1件で、相手の Dome と列を持つ |
| `relations` | 使える関連のすべて。登録順で、相手と、つなぐ列を持つ。`default_contain` には関係しない |
| `permissions` | 閲覧・追加・編集・削除ができるか |

- 項目の `insertable`・`updatable` は、`patch` が追加・編集でその列を受け付けるかを表します。文字列の主キーは `insertable` だけです。cakedome が管理する列、読み取り専用の列、仮想フィールドは、どちらも false です。true でも、値や保存が通ることは約束しません。`row_access(Edit)`・参照先の確かめ・検証は、保存のときに行います。
- 隠した列、読めない列、使えない関連は出ません。つなぐ列の名前を1つでも出せないときは、関連の `join` が `None` になります。閲覧の権限が無いときは、入力できる列だけを出し、`relations` は空です。
- 関連の相手や中間テーブルの Schema は入りません。その Dome の `repo.schema()` で取得します。

Schema の型は `#[non_exhaustive]` です。`ColumnType` と `JoinKeys` の `match` では、将来追加される種類を `_` で扱い、パターンには `..` を付けます。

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
        .foreign_keys
        .iter()
        .find(|k| k.column == field.name)
        .map(|k| k.target.as_str());
    Ok(json!({
        "name": field.name,
        "label": label(&schema.entity.name, &field.name),
        "type": kind,
        "maxLength": max_length,
        "onAdd": field.insertable,
        "onEdit": field.updatable,
        "required": !field.nullable && field.insertable,
        "choices": choices,
    }))
}
```
