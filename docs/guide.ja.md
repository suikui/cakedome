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

Entity は、ふつうの SeaORM の Entity（`DeriveEntityModel`。`Relation` は空）に、serde の `Serialize` と `Deserialize` を付けたものです。関連は、Entity ではなく Dome に宣言します。

1. [準備](#1-準備)
2. [テーブルの設定](#2-テーブルの設定)
3. [Dome](#3-dome)
4. [権限](#4-権限)
5. [Registry と Context](#5-registry-と-context)
6. [読む](#6-読む)
7. [書く](#7-書く)
8. [トランザクションとロック](#8-トランザクションとロック)
9. [削除と復元](#9-削除と復元)
10. [リクエストの値を保存する](#10-リクエストの値を保存する)
11. [フックと observer](#11-フックと-observer)
12. [文言](#12-文言)
13. [Context に入れる値](#13-context-に入れる値)
14. [Schema](#14-schema)

## 1. 準備

このガイドの例は 0.4 の API を使います。

```toml
[dependencies]
cakedome = "0.4"
sea-orm = { version = "2.0", features = ["macros", "sqlx-mysql", "runtime-tokio-rustls"] }
serde = { version = "1", features = ["derive"] }
```

アプリが使う DB ドライバーと非同期ランタイムを SeaORM の側で有効にしてください。Entity は `sea-orm-cli generate entity --with-serde both` で書き出します。cakedome は、行の JSON と入力の変換を Model の `Serialize`・`Deserialize` で行うので、JSON を使わない Entity にも必要です。よく使う部品は、次の2行で入ります。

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

MySQL は、厳密モードのまま使ってください（既定の `sql_mode` にある `STRICT_TRANS_TABLES`）。外すと、列に入らない値を、DB がエラーにせずに変えて保存します。

文字列のキー（`String` の主キーと、関連で結ぶ文字列の列）は完全一致で比べます。`JP`・`jp`・`JP `（末尾に空白）は、3つの別のキーです。DB の列も、同じように比べて保存する設定にしてください。cakedome は設定を確かめません。`patch` は、Entity に書いた長さを確かめます。Rust のコードで入れたキーは確かめないので、はみ出した空白を、DB がエラーにせずに切り詰めることがあります。

| DB | 文字列キーの列 |
|---|---|
| MySQL | `VARCHAR`。照合順序は `utf8mb4_0900_bin` |
| PostgreSQL | `varchar`・`text`。DB は UTF-8、照合順序は deterministic（既定のままでよい）。関連で結ぶ2列は、同じ照合順序か、片方が既定 |
| SQLite | `VARCHAR`・`TEXT` など TEXT affinity の型。照合順序は組み込みの `BINARY`（既定）。主キーと一意索引でも同じ |

**外部キーの列は、参照先の列以上の長さにしてください。** 主キー・`binding_key`・`target_binding_key` のどれで結ぶ列でも同じです。MySQL と PostgreSQL の `VARCHAR(3)` の列に顧客のキー `"ABC "` を入れると、末尾の空白が落ちて `"ABC"` になり、注文は、エラーも出ずに、そのキーを持つ別の顧客に付きます。`Registry::verify` は長さを比べません。

MySQL と PostgreSQL では、列の長さを Entity の長さ以上にします。DB が `abc` と `ABC` を同じキーとみなす設定だと、`contain` と `load` では、顧客 `ABC` に外部キーが `abc` の注文が付きません（`has` と `with_count` では数えます）。`sync` は、大文字・小文字だけが違う組を外して付け直します。

### 列の型

SeaORM で読み書きできる型の列は、そのまま使えます。JSON の形は、Entity に書いた Rust の型の serde で決まります。形を変えるには、serde の属性を書きます（[3章](#列の-json-の形)）。

| 列 | Entity の型 | JSON |
|---|---|---|
| `VARCHAR`・`CHAR`・`TEXT` | `String` | 文字列 |
| `TINYINT`・`SMALLINT`・`INT`・`BIGINT` | `i8`・`i16`・`i32`・`i64` | 数値 |
| 同じものの `UNSIGNED`（MySQL） | `u8`・`u16`・`u32`・`u64` | 数値 |
| `FLOAT`（`REAL`）・`DOUBLE` | `f32`・`f64` | 数値。`f32` の 0.1 は `0.10000000149011612` になる |
| `DECIMAL(10, 2)` | `Decimal`。桁は `column_type` に書く | `"1234.50"` のような文字列。桁は DB が返したまま（SQLite は末尾の 0 を返さず `"1234.5"`） |
| `BOOLEAN` | `bool` | `true`・`false` |
| `DATE` | `Date` | `2026-10-17` |
| `TIME` | `Time` | `09:30:00`。秒より細かい部分があれば `09:30:00.500` |
| `UUID`・`BINARY(16)` | `Uuid` | 文字列 |
| `JSON`・`JSONB` | `Json`、`FromJsonQueryResult` を付けた自分の型 | その値 |
| `BINARY`・`VARBINARY`・`BLOB`・`BYTEA` | `Vec<u8>` | 数値の配列 |
| `ENUM`・`VARCHAR`・`INT` など | `DeriveActiveEnum` を付けた enum | enum の選択肢の名前（DB の値ではない） |
| 配列（PostgreSQL） | この表の型の `Vec<T>` | 配列 |
| 日時 | `DateTimeUtc`・`DateTimeWithTimeZone`・`DateTime`（下記） | |

- **利用者が入力する文字列の列には、長さを書いてください**: `#[sea_orm(column_type = "String(StringLen::N(50))")]`。sea-orm-cli は長さを書き出しません。長さが無いと `patch` は確かめられず、長すぎる値は、PostgreSQL と MySQL では保存のときに断られます。そのときのエラーは、画面に出せる `max_length` ではなく `Db` です。バイト列（`Vec<u8>`）も同じです。
- **小数の列には、桁を書いてください**: `#[sea_orm(column_type = "Decimal(Some((10, 2)))")]`。桁が無いと、`patch` は桁を確かめません。多すぎる小数は、DB が丸めることがあります。PostgreSQL の `NUMERIC` の小数点以下は、`Decimal` が持てる28桁までにしてください。30桁以上の列では、0 に近い負の値を JSON にするときに panic することがあります。
- **MySQL の `BOOLEAN` は、sea-orm-cli が `i8` で書き出します**（MySQL の中では `TINYINT(1)` のため）。`bool` に直してください。JSON が `true`・`false` になります。`soft_deleted_when_false`・`soft_deleted_when_true` に使えるのも `bool` だけです。
- **MySQL の `BINARY(16)` は、sea-orm-cli が `Vec<u8>` で書き出します**。UUID を入れる列なら、`Uuid` に直してください。直さないと、JSON は数値の配列になります。
- **MySQL の `MEDIUMBLOB`・`LONGBLOB` は、sea-orm-cli が、SeaORM の読み飛ばす項目として書き出します**。`#[sea_orm(column_type = "custom(\"LONGBLOB\")")]` と `Vec<u8>` に直してください。長さの上限は [10章](#10-リクエストの値を保存する)にあります。
- **配列の要素の長さと桁は、sea-orm-cli が書き出しません**。`VARCHAR(20)[]` や `NUMERIC(10, 2)[]` の要素は、`patch` が長さと桁を確かめません。確かめたい列には、要素の型を書いてください: `#[sea_orm(column_type = "Array(sea_orm::sea_query::RcOrArc::new(ColumnType::String(StringLen::N(20))))")]`。NULL の要素と、配列の配列は使えません。JSON にする自分の型（`FromJsonQueryResult`）の `Vec` は、配列ではなく `column_type = "Json"` か `"JsonBinary"` の列にしてください。
- **PostgreSQL の `INET`・`INTERVAL` など、Rust の型の無い列は、文字列として読み書きする指定をすると `String` で使えます**: `#[sea_orm(column_type = "Inet", select_as = "text", save_as = "inet")]`。`patch` は、値の形を確かめません。利用者が入力する列なら、`deserialize_with`（[3章](#列の-json-の形)）か `validate` で確かめてください。`10.0.0.256` のような打ち間違いが、保存のときの `Db` エラーになります。
- **PostgreSQL の `CHAR(n)` は、`VARCHAR(n)` にしてください。** 短い値は後ろに空白が付いて読まれ、読んだ値で比べても一致しません。`unique` は重複に気付かず、`update_if` は `Conflict` になります。
- **MySQL の `BINARY(n)`・`CHAR(n)` は、`VARBINARY(n)`・`VARCHAR(n)` にしてください**（`BINARY(16)` の `Uuid` は除く）。`BINARY(n)` は短い値の後ろに 0 を足し、`CHAR(n)` は後ろの空白を消します。送った値と保存された値が違うので、`unique` は重複に気付かず（DB の一意索引があれば `Duplicate`）、同じ値を送るたびに書き込みます。
- **符号なしの整数は、MySQL の表のためのものです。** SeaORM は、PostgreSQL では `u8`・`u16`・`u64` を、SQLite では `u64` を読めません。PostgreSQL の `INTEGER` の列の `u32` は、2,147,483,647 を超える値を保存できません。1バイトの整数の無い PostgreSQL では、`i8` も保存できません。
- **小数は `Decimal`、日付と時刻は chrono の型（`Date`・`Time`・`DateTime`・`DateTimeUtc`・`DateTimeWithTimeZone`）にしてください。** SeaORM では `BigDecimal` と `time` クレートの型も使えますが、`patch` は桁と年を確かめません。`DECIMAL(10, 2)` の列に `1234.567` を送ると、DB が丸めて保存します。`time` の型でマイナスの年を送られると、MySQL では保存も検索も `Db` エラーになり、そのたびに接続が1本使えなくなります。トランザクションの中では、その後の `rollback` も返ってきません。
- **MySQL の `TIME` は、時刻を入れる列に、`TIME(6)` で使ってください。** 桁の無い `TIME` は秒に丸めるので、`23:59:59.9` が、読めない `24:00:00` になり、保存が `Db` エラーになります。桁の無い `DATETIME` の `9999-12-31T23:59:59.9` と、PostgreSQL の `TIME(0)`（Laravel の既定）も同じです。MySQL の `TIME` には「長さ」も入りますが、`100:00:00` のような24時間以上の値がある行は読めず（`Db` エラー）、負の値は符号が落ちて読まれます。PostgreSQL の `TIMETZ` も読めません。**読めない行が1つあると、それを含む一覧はすべて `Db` エラーになります。** トランザクションの外では、このような保存はエラーになっても、行が残ります。
- **MySQL の `MEDIUMINT`・`YEAR` の範囲と、`TEXT` の列に入れる JSON の長さは、`patch` が確かめません。** 外れた値は `Db` エラーになり、`YEAR` の 1〜99 は 2001 や 1999 のような4桁の年に変わります。`INT`・`SMALLINT`・`JSON` の列にするか、`validate` で確かめてください。
- キー（主キーと、関連で結ぶ列）に使えるのは、`i32`・`i64`・`u32`・`u64`・`Uuid`・`String` です。結ぶ列は両側で同じ型にします。Laravel の `id()` は `BIGINT UNSIGNED` なので `u64` で、それを指す外部キーも `u64` です。`TEXT` の列は主キーにできません。主キーが2列以上の表は[下](#複数列の主キー)で説明します。
- **DB が番号を決めない整数の主キーには、`#[sea_orm(primary_key, auto_increment = false)]` を付けてください。** hasOne の子の主キーが、親を指す外部キーを兼ねる表などです。付けないと、SeaORM は DB が番号を決める列とみなします。渡したキーのままで保存できない追加は、エラーにします（`Usage`。SeaORM が行を読み直せなければ `Db`。MySQL の 0、MySQL と SQLite の負の値、`AUTO_INCREMENT` の無い MySQL の列と、SQLite で `BIGINT PRIMARY KEY` と書いた表のすべてのキー）。行を書いた後に分かるので、トランザクションを取り消してください。キーを渡し忘れた追加も `required` にならず、次の番号で保存されるか、`AUTO_INCREMENT` の無い MySQL の列では `Db` になります。
- **SQLite で DB に番号を決めさせる主キーは、`INTEGER PRIMARY KEY` と書いてください**（SeaORM が作る型と同じ）。`BIGINT PRIMARY KEY` には、SQLite は番号を入れません。キーの無い追加は主キーが NULL のまま保存され、SeaORM が別の行を保存した行として返すことがあります。
- 列の型と Rust の型が合うかは、cakedome は確かめません。`INT` の列を `i64` にするなど、合わないときは読み書きが `Db` エラーになります。JSON の列を `Vec<String>` や `Vec<i32>` にすると、SQLite と MySQL では SeaORM が panic します。`Json` か、`FromJsonQueryResult` を付けた型にしてください。
- **SQLite のテーブルを自分の SQL で作るときは、JSON の列の型を `json_text` にしてください**（SeaORM が作る型と同じ）。`JSON` と書いた列では、SQLite が数値を自分の数値に変えます。SeaORM はそれを JSON として読み直せないので、`5` のような数値だけの JSON の保存が `Db` エラーになります。小数の列は `real_decimal(10, 2)` か `REAL` にしてください。`DECIMAL(10, 2)` と書いた列では、SQLite が `1000.00` を整数にするので、SeaORM が読めず、保存と読み取りが `Db` エラーになります。

日時の列の Rust の型は、UTC の時刻を持つ列かどうかで決めます。

| 列 | Entity の型 | JSON |
|---|---|---|
| PostgreSQL の `TIMESTAMPTZ`、MySQL の、UTC の時刻を持つ `DATETIME(6)` か `TIMESTAMP(6)`（下記） | `DateTimeUtc` か `DateTimeWithTimeZone` | `2026-10-17T01:02:03.123456Z` |
| PostgreSQL の `TIMESTAMP`、MySQL の `DATETIME(6)` | `DateTime` | `2026-10-17T01:02:03.123456` |

秒より細かい部分は、0 なら付きません（`2026-10-17T01:02:03Z`）。
`DateTime` は時差の情報を持たず、どの地域の時刻かは cakedome には分かりません。そのため JSON にも時差を付けず、`patch` は時差の付いた値を断ります。sea-orm-cli は `TIMESTAMPTZ` を `DateTimeWithTimeZone` で書き出します。`patch` は、どちらの型でも UTC に直します。PostgreSQL と MySQL は時差を覚えていないので、読んだ行の JSON も UTC です（SQLite では、コードから時差付きで書いた値はそのまま残ります）。登録では DB の列を見ません。PostgreSQL の `TIMESTAMP` の列を `DateTimeUtc` にすると、登録は通りますが、その表の読み取りと保存がすべて `Db` エラーになります。

MySQL の `TIMESTAMP` に入るのは、1970年から2038年1月19日までの日時だけです。新しい表では `DATETIME(6)` を使ってください。すでにある `TIMESTAMP` の列には、Entity に `#[sea_orm(column_type = "Timestamp")]` と書きます。`patch` が、範囲の外の日時を `type` のエラーにします。書かないと、cakedome は `DATETIME` の列と見分けられず、保存が `Db` エラーになります。

### 複数列の主キー

`post_tags(post_id, tag_id)` や `order_lines(order_id, line_no)` のように、主キーが2〜12列の表も、1列の表と同じように使えます。Entity では、それぞれの列に `#[sea_orm(primary_key, auto_increment = false)]` を付けます。

- 主キーは、SeaORM と同じ組で渡します: `repo.get((post_id, tag_id))`。順番は、Entity に書いた主キーの列の順です。
- 追加では、主キーの列を自分で入れます。足りない列は `required`、もう使われている組は最初の列の `unique` のエラーです。論理削除した行の組も使われたままなので、`restore` で戻してください。
- 更新では、どの主キーの列も変えられません。違う値は `ManagedColumn` です。
- hasMany・hasOne の子と、多対多の中間テーブルにも使えます。親や相手の外部キーは、今までどおり cakedome が入れます。
- 関連が結ぶ列は1列です。主キーが複数列の表を指す関連では、`binding_key`（多対多の相手は `target_binding_key`）で1列を選びます。選ばない宣言は、登録の所でコンパイルが通りません。選ぶのは、その列だけで値が重複しない列です（[2章](#2-テーブルの設定)の「一意索引」）。
- observer に渡る `Change::id` は、列ごとの値を並べた `RowId::Composite` です。

## 2. テーブルの設定

cakedome は、表や列の名前から何も推測しません。各 Dome が、管理する列を `Dome::initialize` か、`Registry::add` が返す `DomeConfig` で指定します。何も指定しない表には管理する列が無く、`delete` は行を消します。

| 設定 | 意味 |
|---|---|
| `soft_deleted_when_false(列)` | `delete` は Boolean のフラグを false にし、読むのは true の行だけ。`is_active` のように、使用中の行で true になる列に使う |
| `soft_deleted_when_true(列)` | `delete` は Boolean のフラグを true にし、読むのは false の行だけ。`is_deleted` のように、削除済みの行で true になる列に使う |
| `soft_deleted_at(列)` | `delete` は日時の列に今の時刻（UTC）を入れ、読むのは NULL の行だけ。`deleted_at` のように、削除した日時を持つ列に使う |
| `hard_delete()` | `delete` は行を消す（既定） |
| `created_column(列)`・`modified_column(列)` | 追加と更新で cakedome が今の時刻（UTC）を入れる日時の列。コードで値を渡せば、その値を使う |
| `order_column(列)` | 子と中間テーブルの行を読むときの並び順に使う列。数値・名前・日付など、DB が並べられる型ならよい。同じ値の行は主キーの順。書くのはアプリ |

Boolean のフラグの列は `NOT NULL` にしてください。NULL の行は使用中でも削除済みでもないので、`with_deleted` のほかでは読めません。`soft_deleted_at` の列は逆に、NULL を許す列（`Option<DateTimeUtc>` など）にします。

このガイドで「論理削除のフラグ」と書くときは、この日時の列も含みます。

`soft_deleted_when_false`・`soft_deleted_when_true`・`soft_deleted_at`・`hard_delete` は、最後の指定が勝ちます。管理する列もそれぞれ最後の指定が勝ち、`hard_delete` の前に指定したフラグはもう管理しません。列が役割に合わなければ、登録のときに panic します。フラグは Boolean、作成・更新日時の列は日時、`soft_deleted_at` の列は NULL を許す日時です。この3つの日時のうち2つに同じ列を指定すると、`Registry::verify` が panic します（更新するだけで、作成日時が変わったり、行が削除されたりするため）。並び順の列の型は確かめません。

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
- 関連の `binding_key`・`target_binding_key` に選んだ列（その1列だけの索引）

最後の1つを除き、cakedome は、利用者が読めるエラーを返すために、書く前にこれらを確かめます。`unique` のエラーは、組の先頭の列の名前で返します。利用者に見せない列でも同じです。2つのトランザクションが同時に確かめを通ったときは、索引が後の行を断り、保存は `RepoError::Duplicate` を返します。索引が無ければ、両方の行が残ります。論理削除の表では、この確かめは削除済みの行を数えないので（組にフラグの列を入れる必要はありません）、索引からも除きます。PostgreSQL と SQLite は `CREATE UNIQUE INDEX … ON billings (customer_id) WHERE is_active`、MySQL は `… ON billings ((CASE WHEN is_active THEN customer_id END))` です（削除済みの行で true になるフラグなら `NOT is_deleted`）。削除した行の値を二度と使わせないなら、すべての行に索引を付けます。そのときの保存は `Duplicate` で断られます。

**`binding_key`・`target_binding_key` の列の値は、重複させないでください。** cakedome は重複を調べません。例えば、注文を顧客の会員番号（`account_no`）で結ぶと、注文に保存されるのは番号だけです。同じ番号の顧客が2人いると、次のようになります。

- `select` や `attach` で2人目を選ぶと、エラーなしで成功し、読むと1人目が付いています。
- hasMany では2人が同じ子を持つので、1人目の `delete_all` で、2人目の子も消えます。
- hasOne では、1人目に行があると、2人目への `insert` が `duplicate` のエラーになります。`attach_with`・`sync_with` に2人を一緒に渡したときも同じです。

索引は次のように付けます。

- その1列だけに付けます。`(company_id, account_no)` の索引では、別の会社の同じ番号を防げません。複数列の主キーから選んだ1列も、主キーの索引だけでは重複を防げません。
- 論理削除の表でも、すべての行に付けます。削除済みの行を除くと、削除した顧客の番号を新しい顧客に使え、前の注文が新しい顧客を指します。

重複する列を選んでよいのは、`filter` か `finder` を付けて読むだけにした、hasMany・hasOne・多対多の `binding_key` だけです。主キーが1列の表を主キーで結ぶ関連（`binding_key` を書かない宣言）では、重複は起きません。

DB の既定値で入る列を含む組は、書く前には値が分からないので、確かめません。重複を断るのは索引だけです（`Duplicate`）。

組に生成列を入れないでください。更新や復元で生成列の値が変わるとき、前の値で確かめるので、空いている値を断ったり、重複を見逃したりします。`email_key` が `LOWER(email)` の生成列なら、`unique([TenantId, Email])` と宣言し、一意索引は `(tenant_id, email_key)` に付けます。同じアドレスは確かめで見つかり、大文字と小文字だけが違うものは索引が断ります（`Duplicate`）。

**外部キー制約。** これも cakedome は作りません。親を削除するときに、子が残っているかも調べません（[9章](#9-削除と復元)）。使われている間は消してはいけない親には、外部キーに制約を付けてください。`ON DELETE` は書きません。既定の `NO ACTION` なら、断られた削除は `RepoError::Restricted` になります。`ON DELETE RESTRICT` でも削除は止まりますが、PostgreSQL と SQLite では SeaORM がそのエラーを見分けられず、`Db` エラーのままです。SQLite が制約を確かめるのは `PRAGMA foreign_keys = ON` のときだけです（sqlx は既定で ON にします）。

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

belongsTo の `finder` は、相手を読むときと `belongs_to(A, id).select(相手)` に効きます。保存のときの参照先の確かめには効きません。保存では、相手の Dome を通して利用者が選べる行かだけを、外部キーの列ごとに1回確かめます。DB が自分で値を入れる外部キー（追加での既定値、生成列）も、書いた後に同じように確かめ、選べない行なら `invalid_ref` のエラーにします。このような表は、トランザクションの中で保存し、エラーなら取り消してください（[8章](#8-トランザクションとロック)）。生成列は、`touch`・論理削除・`restore` で変わったときも確かめます。すべての保存で守る決まりは `validate` に書きます。`validate` では DB も読めます。関連は、外部キーの1列と、それが指す1列で結びます。指すのは、ふつうは主キーです（列名は問いません）。主キーが複数列の表を指すときと、主キーでない列を指すときは、`binding_key`（多対多の相手は `target_binding_key`）でその1列を選びます（[1章](#複数列の主キー)）。選んだ列には一意索引が要ります（[2章](#2-テーブルの設定)）。

**1つの外部キーが指す先は1つ**　外部キーに書き込める宣言（belongsTo のすべてと、`filter` も `finder` も無い hasMany・hasOne・多対多）は、同じ表の同じ列を指すようにします。違えば `Registry::verify` が panic します。1つの Dome に、同じ外部キーの belongsTo が2つ以上あるときは、相手の Dome も同じにします。参照先の確かめが、その Dome の権限を通るためです。同じ相手を、条件を変えて何通りに読んでもかまいません（`customer` と、`finder` で法人に限った `corporate_customer` など）。`filter` か `finder` のある hasMany・hasOne・多対多は読むだけなので、ほかの宣言と外部キーを共有できます（`comments.kind` で分ける、記事のコメントと写真のコメントなど）。

関連の名前は、空にできず、`.` も使えません（`contain_path` などで、名前の区切りに使うため）。登録すると panic します。

`initialize` で使えるほかの設定:

| メソッド | 用途 |
|---|---|
| `default(列, json)` | 追加のときの固定の既定値。`patch` でも Rust のコードからの追加でも、値の無い列に入る。新しい注文の `status` のように、利用者が書けない列にも入る（`patch` は入れないまま返し、`insert` が入れる）。入力と同じ形の JSON で書く。その列が受け取らない値と、主キー・作成日時・更新日時・論理削除のフラグの既定値は、`Registry::verify` が panic する。`verify` は DB の種類を知らないので、MySQL だけの上限（`TEXT`・`BLOB` の長さ、`TIMESTAMP` の範囲）を超える値は、`patch` か追加のときのエラーになる |
| `hidden(列)` | どの利用者にも見せない列（パスワードのハッシュなど）。行の JSON と Schema に出さず、`patch` は断る。アプリのコードからは読み書きできる |
| `json_example(列, json)` | 独自の形だけを受け取る列に、読める値の例を1つ渡す（[下記](#列の-json-の形)） |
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

### 列の JSON の形

行の JSON と `patch` の入力は、Model の serde で変換します。形は、ふだんの serde の属性で変えます。

```rust
#[derive(Clone, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::N(1))")]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    #[sea_orm(string_value = "L")]
    Low,
    #[sea_orm(string_value = "H")]
    High,
}

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "tickets")]
#[serde(rename_all = "camelCase")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub priority: Priority,
    #[serde(deserialize_with = "postal_code")]
    pub postal_code: String,
    #[sea_orm(column_type = "Inet", select_as = "text", save_as = "inet")]
    pub address: String,
}

fn postal_code<'de, D: Deserializer<'de>>(json: D) -> Result<String, D::Error> {
    let code = String::deserialize(json)?;
    match code.split_once('-') {
        Some((area, town)) if area.len() == 3 && town.len() == 4 => Ok(code),
        _ => Err(serde::de::Error::custom("use the form 100-0001")),
    }
}
```

このチケットの JSON は `{"id": 1, "priority": "low", "postalCode": "100-0001", "address": "10.0.0.1"}` です。DB の `priority` には `L` が入ります。

- **名前**: `rename_all` と `rename` の名前が、行の JSON・`patch` のキー・項目のエラー・Schema・observer に渡る行のすべてで使われます。`validate` で足すエラーにも、この名前を付けてください。`hide` などの権限、条件、並び替えは、これまでどおり Entity の列で書きます（名前で指定する `order_by_path`・`filter_path` だけは、この名前です）。JSON にするときと読むときの名前が違うか、2つの列の名前が同じか、名前が `_joinData`（中間テーブルの行が入るキー）なら、`Registry::verify` が panic します。SeaORM と serde で名前が違ってしまう項目でも panic します。`rename_all` が `snake_case`・`kebab-case` とその大文字版のときの、端に `_` のある項目（`_version` など）と `_` が2つ続く項目、多くの `rename_all` での、スネークケースでない項目です。項目に `#[serde(rename = "_version")]` と書いてください。**ほかの列の名前を付けないでください。列でない項目にも、列の名前を付けないでください。** cakedome がその列と取り違え、`hide` した値が JSON に出ることがあります（`Registry::verify` では見つからない場合があります）。`Registry::verify` が見つけられず、列が JSON から抜ける書き方も2つあります。JSON にするときと読むときの名前が違う列に `skip_serializing_if` が付いているとき（空でない値を `json_example` に渡すと見つかります）と、`straße` のように大文字にすると文字が変わる名前に、大文字にする `rename_all` を付けたとき（`rename` で名前を書いてください）です。`impl ColumnTrait` を手で書く形の Entity では、変えた名前を `ColumnTrait::json_key` にも書いてください。書かないと、`Registry::verify` が panic するか、その列が JSON から抜けます。
- **値の形**: `with`・`serialize_with`・`deserialize_with` で変えます。日付を別の書式にする、バイト列を base64 にする、などです。
- **出さない・受け取らない**: `#[serde(skip_serializing)]` の列は行の JSON に出ません。`#[serde(skip_deserializing)]` の列は `patch` が `read_only` で断ります。`#[serde(skip)]` は両方です。どれも、名前は Schema に残ります。名前も見せない列は `hidden` にしてください。
- **使わない属性**: `#[serde(default)]` は見ません。省いた列に入れる値は、Dome の `default` で決めます。`#[serde(alias)]` の名前も受け取りません。`#[serde(flatten)]` は使えません（`Registry::verify` が panic します）。

**見本の値**　`patch` は、送られなかった列に見本の値を入れて Model を作り、その後で外します。見本は保存されません。cakedome は、空文字・0・日付などから、その列が受け取る値を起動時に探します。上の `postal_code` のように独自の形だけを受け取る列では見つからず、`Registry::verify` が列の名前を示して panic します。読める値を1つ渡してください。

```rust
struct TicketsDome;

#[async_trait]
impl Dome for TicketsDome {
    type Entity = tickets::Entity;

    fn initialize(e: DomeConfig<'_, tickets::Entity>) -> DomeConfig<'_, tickets::Entity> {
        e.json_example(tickets::Column::PostalCode, json!("100-0001"))
    }

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.extension::<AppUser>().is_some())
    }
}
```

### 仮想フィールド

仮想フィールドは、Dome が JSON にする行ごとに計算する値です（2つの列から作る氏名など）。Rust の型で、JSON の形と Schema での `column_type` が決まります。型は、`Serialize` があり、SeaORM が列の値として扱えるもの（`String`・`i64`・`Decimal`・日時・`DeriveActiveEnum` の enum など）と、その `Option` です。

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
- `can` が偽なら、行を読み書きする前に `Forbidden` になります。`row_access` の外の行は `NotFound` です。HTTP の応答で 401 と 403 を分けるときは、アプリの利用者を見て決めます。
- 一覧・件数・1件・関連・集計は、同じ View の条件を使います。追加には既存の行が無いので、`row_access` を使いません。
- 1行ごとの判定は `before_save`・`before_delete` に書き、`Err(RepoError::Forbidden)` を返します（[11章](#11-フックと-observer)）。
- `hide`・`hidden` で隠した列は JSON に出ませんが、`get`・`find` が返す Model には入っています（アプリのコードで使えるように）。リクエストには Model のままではなく、`to_json` で返してください。パスワードのハッシュのように誰にも見せない列には、`hidden` に加えて `#[serde(skip_serializing)]` も付けておくと、誤って Model のまま返しても出ません。
- 関連は相手の Dome に従います。相手（多対多なら中間テーブルも）を閲覧でき、belongsTo なら外部キーの列を読めるとき、その関連を使えます。
- **`binding_key` で結ぶ列を隠すときは、それを指す子の外部キーも隠してください。** 例えば、顧客の会員番号で注文と結び、会員番号だけを隠すと、`contain` した注文の外部キーに同じ番号が出ます。多対多では、中間テーブルの外部キー（`_joinData` に出ます）です。
- `can`・`row_access`・`column_access` の答えは、1つの `Context` と、そこから始めたトランザクションの中で使い回します。トランザクションの中で得た答えは、取り消すと捨てます。`with_extension` で作り直します。`tokio::join!` などで同時に始めた操作では、最初の答えが出るまで、同じメソッドが2回以上呼ばれることがあります。フックは行ごとに呼びます。
- **この3つのメソッドの中で、自分の Dome を `ctx.repo` で読まないでください。** 読むために同じメソッドがまた呼ばれるので、`Usage` のエラーになります。よくあるのは、利用者の表の Dome です。利用者の行は、リクエストの始めに1回読んで `Context` に入れておくか、権限を確かめない `ctx.conn()` で読みます。

  ```rust
  // 利用者が入っている表の Dome の中
  async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
      let Some(user) = ctx.extension::<AppUser>() else {
          return Ok(false);
      };
      let row = customers::Entity::find_by_id(user.id).one(&ctx.conn()).await?;
      Ok(row.is_some_and(|row| row.is_active))
  }
  ```

- `ctx.repo::<D>().can(action)` と `.column_access()` で、操作をせずに答えだけを読めます（ボタンを出すかどうか、など）。`can(Edit)` は、特定の行を変えられるかまでは答えません。

権限のメソッドを飛ばす方法はありません。シード・バッチ・ログイン前の照会に多くを許すなら、アプリの利用者の型に印（`batch` など）を持たせ、`can` で許します。その印は信頼できるコードだけで付け、利用者から届いた値では付けないでください。ほかのメソッド・フック・検査は、そのときも効きます。

### `row_access` が効く所

`row_access` は、`can` のすぐ後、行を読む前に呼ばれます。返した条件は、行を読む `SELECT` の `WHERE` に入ります。そのため、範囲の外の行は「無い行」と同じ扱いになります。

| 操作 | 使う条件 | 範囲の外の行 |
|---|---|---|
| `find`・`count`・`into_select`・`get` | `View` | 結果に入らない。`get` は `NotFound` |
| `update`・`update_if`・`touch`・`select`・`clear` | `Edit` | `NotFound` |
| `delete`・`purge`・`restore` | `Delete` | `NotFound` |
| `scope(操作)` | その操作 | 返す条件に当てはまらない |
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
- **参照先は、フックや `default` が入れた外部キーでも確かめます。** 申請の作成者を `before_save` で入れるとき、利用者の表を管理者だけが見られるようにしていると、ほかの人の申請は `invalid_ref` で断られます。利用者の表では、`can(View)` を全員に許し、`row_access` で自分の行だけに絞ってください。

  ```rust
  // 利用者が入っている表の Dome の中
  async fn row_access(&self, ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
      let Some(user) = ctx.extension::<AppUser>() else {
          return Err(RepoError::Forbidden);
      };
      if user.admin {
          return Ok(Condition::all());
      }
      Ok(Condition::all().add(customers::Column::Id.eq(user.id)))
  }
  ```

- `UPDATE` の文そのものには、`row_access` の条件は付きません。読んだ後に別の接続がその行を範囲の外へ動かしても、更新は通ります。困るときは、先に行をロックしてください（[8章](#行をロックする)）。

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
- 1か所だけ条件を外して読みたいときは、`option` で自分の型の値を渡し、`before_find` で見ます。

  ```rust
  /// 旧システムの注文も読むときに渡す
  struct WithLegacy;

  // before_find の中
  if options.contains::<WithLegacy>() {
      return Ok(());
  }

  // 読む所
  let every = orders.find().option(WithLegacy).all().await?;
  ```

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

`verify()` は、`default` の値をその列が受け取らない、関連の相手が登録されていない、外部キーの型が合わない、などの誤りで panic します。必ず呼んでください。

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
    .await?; // Option<Loaded<orders::Model>>
let n = orders.find().count().await?;
```

1ページ分の行と全体の件数を出すときは、絞り込みをクロージャに1回だけ書き、両方で使います。

```rust
let open = || {
    orders
        .find()
        .filter(orders::Column::Title.not_like("closed%"))
};
let total = open().count().await?;
let page = open()
    .order_by_desc(orders::Column::Id)
    .limit(20)
    .all()
    .await?;
```

列は、その列と同じ型の値と比べてください。PostgreSQL では、`i64` の列に `Id.eq(3)` ではなく `Id.eq(3_i64)` と書きます。`3` は `i32` になり、接続がその型で SQL を準備するため、後で同じ SQL に `i64` を渡した読み取りが `incorrect binary data format` で失敗することがあります。

たくさんの値のどれかを探すときは、値ごとに条件を足さず、1つの `is_in` にまとめてください（SQLite で約32,000個、ほかの DB で約65,000個まで）。`filter`・`has_where` の繰り返しや `Condition` で条件を千個ほど並べると、スタックがあふれてプロセスが落ちます。SeaORM だけで使っても同じです。

`find().all()` と `first` の行は `Loaded` です。`Loaded` は、Model に、読んだ関連を付けたものです。Model と同じように使えます（`row.title`）。Model そのものが要る所では、`row.into_model()` で取り出します。

`to_json`・`to_json_one` は `Loaded` を受け取ります。`get`・`insert`・`update` が返すのは Model なので、`Loaded::from` で包んでください。

```rust
let list = orders.to_json(&recent).await?;
let json = orders.to_json_one(&Loaded::from(one)).await?;
```

### 関連

関連は `contain` で読み（関連ごとに `IN` の1回のクエリ。多対多は、中間テーブルと相手で2回。30,000 行を超えれば、30,000 行ごとに1回）、`related` で取り出します。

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
```

読む関連は、`if` で選べます。`contain` を付けても、`find` の型は変わりません。

```rust
let mut detailed = orders.find().order_by_desc(orders::Column::Created);
if with_items {
    detailed = detailed.contain(OrdersDome::ITEMS);
}
let rows = detailed.all().await?;
```

1回の読み取りだけ、関連の行を絞ったり並べたりするときは `query` を使います。`with` を付けると、関連の行の関連も読みます（`OrdersDome::ITEMS.with(OrderItemsDome::PRODUCT)` など）。

```rust
let rows = orders
    .find()
    .contain(OrdersDome::ITEMS.query(|q| {
        q.filter(order_items::Column::Name.eq("Pen"))
            .order_by_desc(order_items::Column::Id)
    }))
    .all()
    .await?;
```

もう読んである行（`Loaded` か Model）については、`load` が関連を1つ、主キーごとの表で返します。`load_where` は条件を付けて読みます。

```rust
let items = orders.load(&recent, OrdersDome::ITEMS).await?; // order id -> Vec<order_items::Model>
let pens = orders
    .load_where(&recent, OrdersDome::ITEMS, |q| {
        q.filter(order_items::Column::Name.eq("Pen"))
    })
    .await?;
```

多対多で読んだタグは、中間テーブルの行も持っています（`seq` などの列を使うとき）。JSON では `_joinData` に入ります。

```rust
let rows = orders.find().contain(OrdersDome::TAGS).all().await?;
for tag in rows[0].related(OrdersDome::TAGS)? {
    let link = tag.join_data(OrdersDome::TAGS).expect("read through TAGS"); // &setting_order_tags::Model
}
```

- 論理削除した行は、下のように指定しなければ読みません。関連の相手も、相手の Dome の権限の判定を通ります。
- `to_json` は、この利用者が読める列だけを出します。関連の相手も、単独で読んだときと同じ列を出します（明細の `order_id` なども）。要らない列は `column_access` か `hidden` で隠すか、アプリで取り除いてください。belongsTo の外部キー（注文の `customer_id` など）を隠すと、その関連は読めなくなります。顧客からその値が分かるためで、`contain` は `Forbidden` になり、`contain_default` では顧客が出ません。応答に要らないだけなら、隠さずにアプリで取り除いてください。利用者に知らせてはいけない値なら、隠して、その関連は読まないでください。
- `filter`・`order_by_desc`・`limit` などは、`contain` の前にも後にも書けます。どちらもこの表の行に効きます。`count` は `limit` と `offset` を使いません。
- `first` は1行だけ読みます（`contain` の後でも使えます）。並びを指定してください。指定しなければ、どの行が返るかは決まりません。
- `get_detail(id)` は、`Dome::default_contain` が返す関連を付けて1件を読みます。`find().contain_default()` も同じ経路を使います。`get` と `find().all()` は関連を読みません。

### 関連で絞る・数える・並べる

関連の行があるかどうかで絞れます。どの種類の関連でも使えます。

```rust
let with_items = orders.find().has(OrdersDome::ITEMS).all().await?;
let with_pen = orders
    .find()
    .has_where(OrdersDome::ITEMS, order_items::Column::Name.eq("Pen"))
    .all()
    .await?;
let untagged = orders.find().doesnt_have(OrdersDome::TAGS).all().await?;
```

明細の件数付きの一覧のように、hasMany の行の数を出すときは `with_count` を使います。あるかどうかだけなら `with_exists` です（hasOne でも使えます）。どちらも、関連の行そのものは読みません。

```rust
let rows = orders
    .find()
    .with_count(OrdersDome::ITEMS)
    .with_exists(OrdersDome::ITEMS)
    .all()
    .await?;
for row in &rows {
    let count = row.count(OrdersDome::ITEMS)?; // u64
    let any = row.exists(OrdersDome::ITEMS)?; // bool
}
```

- どれも、`contain` で読める行だけを見ます。削除済みの明細や、利用者に見えない明細は数えません。関連を使えない利用者には `Forbidden` を返します。
- `to_json` には、関連の名前を付けて `items_count`・`items_exists` として出ます。同じ名前の列・関連・仮想フィールドがあると、`to_json` は `Usage` のエラーになります（`row.count(..)` は使えます）。
- 同じ条件で数えて絞るときは、その `filter` を付けた関連を宣言します（[4章](#条件を書く場所)）。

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

並べる列を利用者が選ぶ画面と、2つ以上先の関連の列で並べるときは、`order_by_path` に名前を渡します。`sort` は、画面から届いた `String` です。

```rust
/// この一覧で並べてよい列
const SORTS: [&str; 2] = ["title", "customer.name"];

let mut listed = orders.find();
if SORTS.contains(&sort.as_str()) {
    listed = listed.order_by_path(&sort, sea_orm::Order::Asc);
}
let rows = listed.order_by_desc(orders::Column::Id).all().await?;
```

- 列の名前は、JSON と Schema の `fields` に出る名前です。関連は `.` でつなぎます。`items.order.customer.name` のように hasMany・多対多を通る名前は、相手が1つに決まらないので使えません。
- **`#[serde(rename = "owner.number")]` のように、名前に `.` を含む列は指定できません。** 関連 `owner` の `number` 列と読むので、その関連と列があると、エラーにならずに、そちらの列で並びます。型付きの `order_by` に列を渡すか、`.` の無い名前にしてください。`filter_path` でも同じです（型付きなら `filter`）。
- 行が減らないことと NULL の並び方は、`order_by_related` と同じです。途中の相手が無いか、読めないときも NULL として並びます。
- 無い名前・使えない名前と、この利用者が使えない関連・見えない列は、どれも `UnknownPath` のエラーになります。並び順から、見えない列の値が分かってしまうためです。`#[serde(skip_serializing)]` だけを付けた列は並べられるので、値を知られたくない列は `hidden` にしてください。
- **選んでよい名前の一覧は、アプリが持ってください。** つなげられる関連は10個までですが、つなぐほど、DB が調べる相手が増えます。

### 「または」でつないで絞る・名前で選んだ列で絞る

「明細が1件も無い、または顧客が山田」のように、関連の「ある・無い」を「かつ」「または」でつなぐときは、`PathFilter` を組み立てて `filter_path` に渡します。関連と列は、`order_by_path` と同じく名前で指定します。`name` は、画面から届いた `String` です。

```rust
use sea_orm::ExprTrait;

let filter = PathFilter::any()
    .column("customer.name", move |column| column.eq(name.as_str()))
    .doesnt_have("items", PathFilter::all())
    .has(
        "items",
        PathFilter::all()
            .column("name", |column| column.eq("Pen"))
            .column("seq", |column| column.gt(1)),
    );
let rows = orders.find().filter_path(filter).all().await?;
```

これは、顧客名が `name` か、明細が1件も無いか、「Pen」が2番目以降の明細にある注文です。

- `PathFilter::all()` は「かつ」、`PathFilter::any()` は「または」です。条件が1つも無ければ、`all` はすべての行、`any` は0件になります。`nest` で入れ子にできます。`filter`・`has` や、2つ目の `filter_path` とは「かつ」でつながります。
- **1件の明細についての条件は、1つの `has` の中にまとめて書いてください。** `.column("items.name", ..).column("items.seq", ..)` と並べると、「Pen の明細がある」と「2番目以降の明細がある」になり、別々の明細でも当てはまります。
- 相手の無い行は、`is_null` でも当てはまりません。相手の無い行も出すときは、`any` に `doesnt_have` を足してください。
- 相手は、`has` と同じく、利用者が読める行だけです。読めない明細しか無い注文は、`doesnt_have` に当てはまります。
- 無い名前と、この利用者が使えない関連・見えない列は、どれも `UnknownPath` のエラーになります。絞った結果から、見えない列の値が分かってしまうためです。`#[serde(skip_serializing)]` だけを付けた列では絞れるので、値を知られたくない列は `hidden` にしてください。
- 値は、列の型に変えてから渡してください。型が違うと、PostgreSQL では `Db` エラーになり、MySQL ではエラーにならずに別の行に当たることがあります（文字列の列に数値の 0 を渡すと、`"abc"` にも当てはまります）。DB の `ENUM` の列には、`column.eq(ActiveEnum::as_enum(&State::Signed))` のように書きます（`sea_orm::ActiveEnum`。`State::Signed.as_enum()` と書くと、`ExprTrait` の同じ名前のメソッドになり、コンパイルが通りません）。
- **値の無い行を探すときは `is_null()` を使ってください。** 型付きの `filter` と違い、`column.eq(None)` と `column.ne(None)` は、エラーにならず、どの行にも当てはまりません。
- **選んでよい名前の一覧は、アプリが持ってください。** つなげられる関連は、入れ子の `has` も通して10個までです。その中での重い検索は、cakedome は止めません。
- **利用者が足せる条件の数も、アプリで決めてください。** MySQL では、関連の条件を `all` に7個以上並べると、検索が遅くなることがあります。多対多などでは、そこから1個足すごとに時間が10倍ほどになり、10個ほどで、いつまでも終わらなくなることがあります。同じ1件についての条件なら、1つの `has` にまとめれば避けられます。MySQL の `max_execution_time` も設定しておくと、長すぎる検索は `Db` エラーで終わります。
- 条件は、1つの検索で100個までです。超えると `TooManyConditions` のエラーになります。多すぎると、スタックがあふれてプロセスが落ちるためです。`column`・`has`・`doesnt_have`・`nest` を1個ずつ、入れ子の中も、何回か呼んだ `filter_path` も合わせて数えます。条件の無い `filter_path` も1個です。たくさんの値のどれかを探すときは、1つの `column` で `is_in` を使ってください。SQLite では、関連を何段も入れ子にすると、100個より少なくても `Db` エラーになることがあります（式の深さに上限があるため）。

### 大量の行を分けて読む

書き出しやバッチのように大きな表を読むときは、`chunk_by_id` で少しずつ読みます。主キーの順に進むので、途中で行を削除しても、抜けたり2回読んだりしません。

```rust
let mut chunks = orders.find().contain(OrdersDome::ITEMS).chunk_by_id(500)?;
while let Some(page) = chunks.next_page().await? {
    for order in &page {
        // ...
    }
}
```

自分で `order_by`・`limit`・`offset` を付けると、`Usage` のエラーになります。

### 合計・集計・一部の列

`Find` に無い読み方は、SeaORM で書きます。`into_select` は、見える行だけに絞った SeaORM の `Select` を返します。顧客ごとの注文の数と、選択肢に使う2列だけの読み取り:

```rust
let per_customer: Vec<(i64, i64)> = orders
    .find()
    .into_select()
    .await?
    .select_only()
    .column(orders::Column::CustomerId)
    .column_as(orders::Column::Id.count(), "orders")
    .group_by(orders::Column::CustomerId)
    .into_tuple()
    .all(&ctx.conn())
    .await?;

#[derive(Debug, DerivePartialModel)]
#[sea_orm(entity = "orders::Entity")]
struct Choice {
    id: i64,
    title: String,
}

let choices: Vec<Choice> = orders
    .find()
    .into_select()
    .await?
    .order_by_asc(orders::Column::Title)
    .into_partial_model()
    .all(&ctx.conn())
    .await?;
```

`into_select` は `can(View)` を確かめ、`row_access(View)`・論理削除・`before_find` と、`Find` に書いた条件（`filter`・`has`・`only_deleted` など）を付けます。後から `filter` を足しても、範囲は広がりません。並び・`limit`・`offset`・ロックは引き継がないので、`Select` に書いてください。その後は SeaORM の問い合わせなので、次のことに気をつけてください。

- **`join` した相手の表には、その Dome の条件が付きません。** 見えない顧客の名前も読めてしまいます。相手の `scope(Action::View)` を足してください。

  ```rust
  let to_customer: RelationDef = orders::Entity::belongs_to(customers::Entity)
      .from(orders::Column::CustomerId)
      .to(customers::Column::Id)
      .into();
  let visible = ctx.repo::<CustomersDome>().scope(Action::View).await?;
  let titles_and_names: Vec<(String, String)> = orders
      .find()
      .into_select()
      .await?
      .join(JoinType::InnerJoin, to_customer)
      .filter(visible)
      .select_only()
      .column(orders::Column::Title)
      .column(customers::Column::Name)
      .into_tuple()
      .all(&ctx.conn())
      .await?;
  ```

- **別名を付けて結合した表には、`scope` が効きません。** `scope` の条件は、元の名前の表の列を指すからです。社員とその上司のように同じ表どうしを結合すると、`scope` を足しても絞られるのは社員だけで、見えない上司の名前が読めてしまいます。見える行の主キーを `subquery` で取り、別名の側をそれで絞ってください。

  ```rust
  use sea_orm::sea_query::{Expr, ExprTrait};

  let to_boss: RelationDef = employees::Entity::belongs_to(employees::Entity)
      .from(employees::Column::BossId)
      .to(employees::Column::Id)
      .into();
  let staff = ctx.repo::<EmployeesDome>();
  let visible = staff.find().subquery(employees::Column::Id).await?;
  let names_and_bosses: Vec<(String, String)> = staff
      .find()
      .into_select()
      .await?
      .join_as(JoinType::InnerJoin, to_boss, "boss")
      .filter(Expr::col(("boss", employees::Column::Id)).in_subquery(visible))
      .select_only()
      .column(employees::Column::Name)
      .column_as(Expr::col(("boss", employees::Column::Name)), "boss_name")
      .into_tuple()
      .all(&ctx.conn())
      .await?;
  ```

- 列の権限（`column_access`）は、`all` が返す行と同じく効きません。
- **整数の列の合計（`sum`）の型は、DB と列の型で違います。** MySQL の合計と、PostgreSQL の `BIGINT` の列の合計は小数なので、`Decimal` で受け取ります。SQLite の合計と、PostgreSQL の `SMALLINT`・`INT` の列の合計は整数なので、`i64` で受け取ります。`Decimal` では読めません。`cast_as("BIGINT")`（MySQL は `"SIGNED"`）を付ければ、どれも `i64` で受け取れます。行が1つも無ければ NULL なので、`Option` で受け取ります。

### 削除した行

ゴミ箱の画面のように、削除した行を見せるとき:

```rust
let trash = orders.find().only_deleted().all().await?; // 削除済みだけ
let all = orders.find().with_deleted().all().await?; // 削除済みも含める
```

どちらでも `can(View)`・`row_access(View)`・`before_find` は付きます。効くのはこの表の行だけで、`contain` した行、数えた行、絞り込みに使う関連の行は、削除済みを除いたままです。行の JSON には、論理削除のフラグもほかの列と同じように出るので、削除済みの行を見分けられます。出さないときは `hidden` を付けます。論理削除でない表で使うと、実行したときにエラーになります。行を戻すには、[9章](#9-削除と復元)の `restore` を使います。

### いつも読む関連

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

### 名前で選んだ関連

一覧に出す関連を利用者が選ぶ画面では、`contain_path` に関連の名前を渡します。関連の関連は `.` でつなぎます。`chosen` は、画面から届いた `Vec<String>` です。

```rust
/// この一覧で選んでよい関連
const CHOICES: [&str; 3] = ["customer", "items", "items.product"];

let mut listed = orders.find();
for path in chosen.iter().filter(|path| CHOICES.contains(&path.as_str())) {
    listed = listed.contain_path(path);
}
let rows = listed.all().await?;
```

- 読んだ関連は、`contain` と同じく `related` と `to_json` で取り出せます。
- `items` と `items.product` のように重なる名前は、まとめて1回だけ読みます。`contain_default` と重なっても同じです。`contain` した関連で始まる名前は `Usage` のエラーになるので、どちらかにそろえてください。
- 無い名前と、この利用者が使えない関連は、どちらも `UnknownPath` のエラーになります。`contain` は、使えない関連に `Forbidden` を返しますが、名前を利用者が選ぶときに分けると、その関連があることが分かってしまうためです。
- **選んでよい名前の一覧は、アプリが持ってください。** つなげられる関連は10個までで、超えると `UnknownPath` になります。それでも、一覧が無ければ、`items.order.items.order` のように互いを指す関連を選ばれて、メモリを使い切ることがあります。読んだ行は親ごとに持つので、つなぐたびに掛け算で増えるためです。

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

`insert(am)` は行を追加します。主キーを自分で決めた行も `insert` です（文字列の主キーか、複数列の主キーがもう使われていれば `unique` のエラー）。`update(id, changes)` は既にある行を変えます。`changes` の主キーは、入れないか同じ値にします。違う値は `ManagedColumn`、行が無いか範囲の外なら `NotFound` です。追加が更新に変わることは無いので、追加のつもりで既存の行を上書きすることはありません。

どちらも、権限を確かめ、`before_save` を呼び、書く値で `validate`・一意と参照先の確かめを行い、`after_save` を呼びます。`created`・`modified`・論理削除のフラグは cakedome が入れます。自分で入れた `created`・`modified` は、今の時刻の代わりにその値で保存します（古いデータの移行など。マイクロ秒より細かい部分は切り捨てます）。論理削除のフラグに、削除済みの値を入れると `ManagedColumn` です。使用中の値（`is_active` なら true）は入れても変わらないので、読んだ行をコピーして追加できます。コピーするときは、主キーと `created`・`modified` を `NotSet` に戻してください（戻さなければ、元の行の日時で保存します）。エラーは `RepoError` で、`Validation(errors)`・`Forbidden`・`NotFound`・`Duplicate` などです（[エラー](#エラー)）。

**更新は、今の行と違う値だけを書きます。** `update`・`update_if` と関連の操作のどれでも同じです。入れた列をすべて列の権限で確かめてから（同じ値の列も）、今の行と同じ値を外します。違う列が無ければ、`before_save`・検証・UPDATE・`after_save`・observer のどれも行わず、`modified` も変わりません。更新日時だけを進めるときは `touch(id)` を呼びます。

### 関連を書く

`insert` と `update` は、その行だけを書きます。子・中間テーブルの行・belongsTo の外部キーは、アプリが呼ぶ操作で書きます。まとめて確定するか取り消すときは、トランザクションの Repo で呼びます。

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

途中の `?` で関数を抜けると、トランザクションを捨て、その中の操作をすべて取り消します。トランザクションの外では、途中で失敗した操作が、それまでに書いた行は残ります（[8章](#8-トランザクションとロック)）。

中間テーブルに、並び順や役割のような列があるときは、`attach_with`・`sync_with` で、相手の ID と一緒に値を渡します。

```rust
let seq_5 = setting_order_tags::ActiveModel {
    seq: Set(5),
    ..Default::default()
};
tags.attach_with(vec![(tag.id, seq_5)]).await?;
```

もう付いている相手なら、渡した列だけを更新します。`attach_with` は、渡さなかった相手を外しません。`sync_with` は外します。違いはこれだけです。

| 種類 | ハンドル | 操作 |
|---|---|---|
| belongsTo | `belongs_to(A, id)` | `select(target)`・`clear()` |
| hasOne | `has_one(A, id)` | `insert(am)`・`update(changes)`・`delete()`・`nullify()` |
| hasMany | `has_many(A, id)` | `insert(am)`・`update(id, changes)`・`delete(id)`・`delete_all()`・`nullify(id)` |
| 多対多 | `belongs_to_many(A, id)` | `attach(ids)`・`detach(ids)`・`detach_all()`・`sync(ids)`・`attach_with(pairs)`・`sync_with(pairs)`・`update_join(target, changes)` |

- 操作で指定しなかった行は、そのまま残ります。子を削除するのは `delete` と `delete_all` だけです。`sync` が消すのは中間テーブルの行だけで、タグ自体は残ります。
- 子や中間テーブルの行の操作に要るのは、親の閲覧だけです（`can(View)` と、`row_access(View)` の中の親。満たさなければ `Forbidden`・`NotFound`）。親は読むだけで、書くこともロックすることもしません。親の Edit・保存のフック・`modified` は関わりません。親も変えるときは、同じトランザクションで親の `update`・`update_if`・`touch` を呼びます。
- 「確定した注文には明細を足せない」のような決まりはアプリが書きます。親のフックは呼ばれないので、明細の Dome の `before_save` かサービスで注文を確かめます。
- 子の外部キーと、中間テーブルの行の2つのキーは、cakedome が親から入れます。自分で入れるなら、親と同じ値だけです。違う値は `ManagedColumn` です。別の親の子は `NotFound`、選べない相手は `invalid_ref` になります。子や中間テーブルの Dome の `before_save` は、そのキーを変えられます。そのときは、変えた値で検証して保存します。
- **DB が値を決めることのある外部キーには、belongsTo を宣言してください。** 子や中間テーブルの外部キーが生成列なら、元の列を変えると、行が別の親へ移ったり、外部キーが NULL になったりします。元の親の関連から変えたときも同じです。論理削除のフラグから決まる生成列なら、削除でも変わります。追加でも、`before_save` が外部キーを `NotSet` に戻すと、既定値・生成列・自動採番が親を決めます。これだけではエラーになりません。その列に belongsTo があれば、指す行を利用者が見られないときに `invalid_ref` で断ります。書いた後に確かめるので、トランザクションを取り消してください。belongsTo が無ければ、何も確かめません。
- DB のトリガーが、保存した外部キーを別の値に書き換えることには、対応していません。関連の操作も通常の保存も、書き換えた先が指定した行か、利用者が見られる行かを確かめずに成功します。書き換えるトリガーを作るなら、削除済みの行などを指さないように、トリガーの中で確かめてください。
- `binding_key`・`target_binding_key` で結ぶ関連では、その列の値を、操作の始めに1回だけ読みます。関連の操作で動くフックの中で、その値を別の行に付け替えないでください（論理削除して、同じ値の行を作り直すのも同じです）。書いた行が、指定した行ではなく、その別の行を指したまま成功します。付け替える処理は、関連の操作の前か後に呼んでください。
- 行を別の親へ動かせないようにするには、子か中間テーブルの Dome の `column_access` で、外部キーを `read_only` にします。`insert`・`attach`・`sync` は、それでも外部キーを入れられます。`nullify` は、belongsTo の `select`・`clear` と同じく `Forbidden` です。外部キーが生成列なら、計算の元の列を `read_only` にします。元の列を書ける人は、行を動かせるためです。
- 子と中間テーブルの行は、それぞれの Repo を通して書きます。その Dome の権限・列の権限・検証・フック・observer が働きます。
- belongsTo の `select`・`clear` は、`update` と同じく、外部キーを持つ行をその行の Edit の権限と列の権限で更新します。相手の行は変えません。
- `nullify` は子を残し、外部キーを NULL にします。NULL を許さない列（DB が許しても、Rust の型が `Option` でない `i64` のように許さない列も）なら `required` のエラーで、代わりに子を削除することはしません。
- `delete_all`・`detach_all`・`sync`・`sync_with` は、親のすべての行が利用者に見えるときだけ動きます（見えなければ、何も変える前に `Forbidden`）。`detach_all` は、相手が論理削除済みや存在しない中間テーブルの行も外します。対象は始めに決めた行です。前の行のフックが後の行を関連から外していれば `Usage`、消していれば `NotFound` です。フックが足した行は残ります。
- hasOne の操作は、親の今の行が利用者に見えなければ、どれも `Forbidden` です。hasMany の1行の操作が、見えない子に `NotFound` を返すのとは違います。今の行が無ければ、`update`・`delete`・`nullify` は `NotFound` です。
- `attach`・`detach`・`sync` に同じ ID を2回渡すと、1回とみなします。`attach_with`・`sync_with` では、どちらの値か決められないので、2つ目以降の位置に `duplicate` のエラーを返し、何も書きません。
- `attach`・`sync`・`attach_with`・`sync_with` は、渡された ID を、何かを書く前に確かめます。その後で1行が検証で断られても、残りの行は書きます。断られた行のエラーを、まとめて返すためです。検証以外のエラーでは、その行で止まります。トランザクションの外では、書いた行は残ります。
- `attach_with`・`sync_with` は、足す行を Add、更新する行を Edit の権限で書きます。値を渡さなかった組は書かないので、Edit は要りません。値を渡した組の相手が見えなければ `invalid_ref` です。
- `target_binding_key` を使う多対多では、`attach`・`sync`・`attach_with`・`sync_with` に渡した見えない相手は、いつも `invalid_ref` です。もう組があって、値を渡さないときも同じです。答えを変えると、その列の値が利用者に分かってしまうためです。
- `attach`・`sync`（`attach_with`・`sync_with` も）は、相手を選べるかを、中間テーブルの行を書く前にまとめて確かめます。中間テーブルの Dome に親への belongsTo があれば、親も、組を足し始める前に1回だけ確かめます（`sync` では、外す組を外した後です）。その後で、中間テーブルの行のフックが親や相手を論理削除しても、範囲の外にしても、残りの組は付きます。そういう処理は、操作の後に呼んでください。1組ごとに確かめたいときは、親と相手への belongsTo を宣言した中間テーブルの Repo で、1行ずつ `insert` します。相手には例外があります。主キーに入っていない列を `target_binding_key` に選び、中間テーブルの Dome に相手への belongsTo があるときは、行を足すときにも確かめるので、`invalid_ref` です。
- 中間テーブルが論理削除なら、外した組の行は残っています。`post_tags(post_id, tag_id)` のように組が主キーだと、同じ組をもう一度 `attach`・`sync` すると `unique` のエラーになります。中間テーブルの Repo の `restore((post_id, tag_id))` で戻してください（[9章](#行を戻す)）。
- 1行の操作（`insert`・`update`・`update_join`）のエラーは、列名をキーにした `Validation` です。`attach`・`sync`・`attach_with`・`sync_with` の入力ごとのエラーは `RepoError::IndexedValidation` で、渡した ID の位置（`attach`・`sync` で2回渡した ID は最初の位置）と、中間テーブルの行なら列を持ちます。`tags.1._joinData.note` のようなフォームの項目名は、アプリが組み立てます。関連全体のエラーは、関連名をキーにした `Validation` のままです。
- 子の並び順を変えるときは、アプリが並び順の列を更新します。宣言した `order_column` は、読むときの既定の順に使います。

### たくさんの行を一度に書く

1つの文で多くの行を変えるときも、SeaORM で書きます。`scope(操作)` は、その操作をしてよい行の条件を返します。注文の2番目からの明細を、1つずつ後ろにずらす例:

```rust
use sea_orm::sea_query::{Expr, ExprTrait};

let editable = ctx.repo::<OrderItemsDome>().scope(Action::Edit).await?;
let moved = order_items::Entity::update_many()
    .col_expr(
        order_items::Column::Seq,
        Expr::col(order_items::Column::Seq).add(1),
    )
    .filter(editable)
    .filter(order_items::Column::OrderId.eq(order.id))
    .filter(order_items::Column::Seq.gte(2))
    .exec(&ctx.conn())
    .await?; // moved.rows_affected
```

在庫や閲覧数を1増やすときも、この形にします。読んで1を足して `update` すると、同時に行ったときに片方が失われます。

`scope` は `can(操作)` を確かめ（偽なら `Forbidden`）、その操作の `row_access`・論理削除・`before_find` の条件を返します。まとめて追加するときは、まだ行が無いので条件はありません。`can` だけを確かめます（`scope(Action::Add)` は `Usage`）。

```rust
if !ctx.repo::<OrderItemsDome>().can(Action::Add).await? {
    return Err(RepoError::Forbidden);
}
order_items::Entity::insert_many(rows)
    .exec_without_returning(&ctx.conn())
    .await?;
```

書くのは SeaORM なので、次のことは起きません。要るときは、`update`・`delete` を1行ずつ呼びます。

- フック・`validate`・参照先と `unique` の確かめ・observer は動きません。
- 作成日時・更新日時・`default` の値・論理削除のフラグは入りません。自分で入れてください。
- **`delete_many` は、論理削除の表でも行を本当に消します。** 論理削除にするなら、`update_many` でフラグを変えます。
- 列の権限（`column_access`）は効きません。
- MySQL では、`row_access` や `before_find` の条件が、書く表そのものを副問い合わせで読むと `Db` エラー（1093）になります。

### エラー

| `RepoError` | 起きたこと | ふつうの応答 |
|---|---|---|
| `Validation`・`IndexedValidation` | 入力を断った | 422 とエラーの中身 |
| `Forbidden` | この利用者には許されていない | 403 |
| `NotFound` | 行が無い、削除済み、利用者の範囲の外 | 404 |
| `UnknownPath` | 名前で選んだ関連・列が無いか、この利用者には使えない | 400 |
| `TooManyConditions` | `filter_path` の条件が、合わせて100個を超えた | 400 |
| `Conflict`・`Duplicate`・`Restricted` | `update_if` の条件が偽、一意索引が値を断った、行がまだ使われている | 409 |
| `App` | フックが返した、アプリのエラー | アプリが決める |
| `Db` | DB が文を断った、DB につながらない | 500 |
| `Usage`・`NotRegistered`・`ManagedColumn`・`BeforeFindReentered` | アプリの間違い。同じ関連を2回 `contain` した、登録していない宣言を使った、権限のメソッドで自分の Dome を読んだ、など。利用者の入力では起きない（`contain` した関連を、`contain_path` で選べる名前にも入れたときを除く）。`Usage` は、関連の操作の間に別の接続が行をほかの親へ移したときも | 500。コードを直す |

`RepoError` の値は増えることがあるので、`match` の最後に `_` を書いてください。

500 にするエラーの文は、利用者に見せないでください。`Db` の文は DB が作ったもので、表・列・制約の名前や値が入ることがあります。文は記録に残し、利用者にはアプリが決めた文を返します。

```rust
let saved = orders.insert(am).await;
if let Err(RepoError::Db(error)) = &saved {
    tracing::error!(%error, "could not save the order"); // 利用者には「保存できませんでした」とだけ返す
}
```

フックがアプリの都合で失敗したときは、`RepoError::app` で返します。ほかのエラーと同じく保存はそこで終わり、呼び出し元は元の値を受け取れます。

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

## 8. トランザクションとロック

`ctx.begin()` が返す `Transaction` は、元の `Context` と同じように使えます。

```rust
let tx = ctx.begin().await?;
tx.repo::<OrdersDome>().update(order.id, changes).await?;
tx.repo::<OrderItemsDome>().delete(item.id).await?;
tx.commit().await?;
```

保存・削除・`touch`・関連の操作は、呼んだトランザクションの中で動きます。`commit` すると、フックと observer が渡された `Context` で書いたものも含めて残ります。`rollback` するか、`Transaction` を捨てると、すべて取り消されます。

**cakedome は自分からトランザクションを始めません。** トランザクションの外では、文が1つずつその場で確定し、エラーの前に書いたものは残ります。次のときは、アプリがトランザクションを始めてください。

- 注文と明細のように、いくつかの操作をまとめるとき。
- `sync`・`delete_all` のように、何行も書く操作。途中で失敗することがあります。
- 保存のフックや observer が、別の行を書く・行をロックする・書いた後に失敗することがあるとき。
- belongsTo を宣言した外部キーの値を、DB が決める表を保存するとき。

権限・検証・利用者が送った外部キーで断られた行は、トランザクションが無くても書かれません。書く前に確かめるためです。1行の保存で、書いた後に確かめるのは2つだけです。DB が決めた外部キーの指す行を利用者が選べるかと、渡した主キーのまま保存できたかです。このほか、DB が丸めた値を読み直せないときも、書いた後に `Db` エラーになります。

エラーの後にトランザクションで何ができるかは、エラーによって違います。

| トランザクションの中で起きたこと | その後 |
|---|---|
| 文が失敗した（読み取り、フックの中、`ctx.conn()` で流した文、索引や制約に断られた保存も） | `rollback` だけできます。後の読み書きと `commit` は、すべてエラー（`Db`）です |
| 文の実行中に、操作が打ち切られた | 同じ |
| `ctx.repo` で書いた行を、読み直せない（DB が時刻を `24:00:00` に丸めたときなど） | 同じ |
| 文は失敗せずに、書き込みが断られた（検証エラー・`Forbidden`・`NotFound`・`Conflict`・フックの `Err`） | 続けられ、`commit` もできます |

フックが文の失敗を無視しても同じです。トランザクションの中では、その保存も失敗します。**何が書かれたか分からなければ、どのエラーの後でも取り消してください。** フックが先に別の行を書いていたのか、行を書いた後に断られたのかは、エラーからは分かりません。ふつうは `?` で抜ければ、トランザクションが捨てられて取り消されます。デッドロックのときは、トランザクションを最初からやり直してください。

`ctx.conn()` を使って SeaORM で直接書いた行を読み直せないときは、cakedome には分からず、`commit` できてしまいます。読めない行が残ると、その行を含む一覧も失敗します。SeaORM が返したエラーは無視せずに、`?` で返すか、`finish` に渡してください。フックの中でも、`?` で呼び出し元に返します。

```rust
let tx = ctx.begin().await?;
let result = order.insert(&tx.conn()).await;
let order = tx.finish(result).await?; // Ok なら確定、Err なら取り消し
```

検証で断られた行を飛ばして、残りを保存する例です。使えるのは、フックが別の行を書かず、`after_save` と observer がエラーを返さず、belongsTo を宣言した外部キーの値を DB が決めることも無いテーブルだけです。そうでないと、断られた行やフックの書いた行が残ることがあります。

```rust
let tx = ctx.begin().await?;
let mut skipped = Vec::new();
for name in names {
    let customer = customers::ActiveModel {
        name: Set(name),
        ..Default::default()
    };
    match tx.repo::<CustomersDome>().insert(customer).await {
        Ok(_) => {}
        Err(RepoError::Validation(errors)) => skipped.push(errors),
        Err(error) => return Err(error),
    }
}
tx.commit().await?;
```

トランザクションは入れ子にできません。中で `begin` を呼ぶとエラーになり、何も変わりません。フックの中では呼ばないでください。アプリが先にトランザクションを始めていると、失敗します。一部だけを取り消したいときは、トランザクションを分けて、順に使います。

1つのトランザクションの操作は、`tokio::join!` などで重ねて呼べます。ただし、書き込みはフックも含めて1つずつ動き、ほかの書き込みと SQL は終わるのを待ちます。読み取りで待つのは SQL だけで、`can`・`row_access`・`before_find` は、保存が終わる前に動くことがあります。保存した結果を使う読み取りは、保存を `await` してから呼んでください。書き込みの中で文が失敗すると、待っていた操作もエラーになります。順番を待っている間に打ち切られた操作は、まだ何もしていないので、トランザクションは続けられます。重ねた操作は、`join!` のように全部の終わりを待つか、捨ててください。`select!` に `&mut` で渡して終わらなかった操作などを、待たずに持ったままにすると、順番がそこで止まり、次の操作が進まなくなることがあります。フックの中では、渡された `Context` で読み書きしてください。外の `Transaction` を使うと、そのフックを呼んだ保存の終わりを待って止まります。

`ctx.conn()` で `BEGIN`・`COMMIT`・`ROLLBACK` を流さないでください。MySQL では DDL も同じです。cakedome はトランザクションが終わったことに気づけず、その後の文はトランザクションの外で動きます。

### 古くなった保存を断る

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

`update_if(id, changes, 条件)` は、行が条件を満たすときだけ更新します。ふだんの権限・`row_access`・列の権限を確かめた後、`before_save` の前に条件を確かめ、書くときにも `UPDATE` の `WHERE` でもう一度確かめます。条件が偽なら `Conflict` で、その行は書きません。1回目の確かめは、もう古くなっている保存を、フックや検証の前に断るためのものです。`before_save` が呼ばれた後に `Conflict` になるのは、2回の確かめの間に条件が成り立たなくなったときです（別の接続か、自分のフックがその行を書き換えた）。そのとき、フックが書いたものは、取り消さなければ残ります。`update` は条件を確かめません。

何を防げるかは、条件によって違います。

- **ほかの人の保存を上書きしない**: 保存のたびに変わる値を条件にします。バージョンの列（`Column::Version.eq(読んだ値)`。次の番号は `changes` に入れる）か、DB から読んだ `modified` です。同じ値を読んだ2つの保存は、片方が `Conflict` になります。ただし、その行の列に違う値が1つも無ければ、`update_if` は条件を確かめるだけで何も書かず、同時の保存を防げません。明細だけを変えるときは、下の手順を使ってください。`modified` を使えるのは、列がマイクロ秒まで持つときです。秒までの列（PostgreSQL の `TIMESTAMPTZ(0)`、MySQL の `DATETIME`）では、同じ秒の保存で値が変わらず、後の方が上書きします。確実に防ぐには、バージョンの列を使い、その行を変えるすべての所で番号を進めてください。
- **業務の条件**（`Column::Status.eq("draft")` など）: 条件に合わなくなった行を変えないだけです。どちらも下書きのままにする2つの保存は、両方とも成功し、後の方が上書きします。

いくつかの条件は `Condition::all()` でまとめます。

**明細だけを変える保存**では、先に注文をロックし、ロックした行の `modified` を比べます。最後に `touch` で `modified` を進めます。`update_if` の後に `touch` を呼ぶだけでは、同じ `modified` を読んだ2人の保存が両方とも成功し、後の方が上書きします。秒までの列では、`touch` しても `modified` が変わらないことがあるので、この手順でも防げません。バージョンの列を使ってください。

```rust
let tx = ctx.begin().await?;
let in_tx = tx.repo::<OrdersDome>();
let current = in_tx
    .find()
    .filter(orders::Column::Id.eq(order_id))
    .lock_exclusive()
    .first()
    .await?
    .ok_or(RepoError::NotFound)?;
if current.modified != read_at {
    return Err(RepoError::Conflict);
}
in_tx.has_many(OrdersDome::ITEMS, order_id).insert(item).await?;
in_tx.touch(order_id).await?;
tx.commit().await?;
```

バージョンの列があれば、ロックの代わりに、毎回 `changes` に次の番号を入れて `update_if` を呼ぶ方法もあります。番号は必ず変わるので、書くときにも条件が確かめられます。

MySQL では、更新する表そのものを副問い合わせで読む条件は、`Db` エラー（1093）になります。例えば「この顧客に、ほかに未払いの注文が無い」です。このような決まりは `validate` で確かめてください。また、SQLx が「条件に合った行の数」を返す既定の設定のまま使ってください（`found_rows(false)` にしない）。

### 行をロックする

**cakedome は自分から行をロックしません。必要な所で、自分でロックしてください。** cakedome は、`row_access` の中の行を読み、フックを呼び、主キーで行を書きます。その間に別の接続が行を変えることがあります。それで困る所では、トランザクションの最初に、`find().lock_exclusive()`（`SELECT … FOR UPDATE`）で行を読んでください。ほかのトランザクションの変更は、このトランザクションが終わるまで待ちます。

```rust
let tx = ctx.begin().await?;
let in_tx = tx.repo::<OrdersDome>();
in_tx
    .find()
    .filter(orders::Column::Id.eq(order.id))
    .lock_exclusive()
    .first()
    .await?
    .ok_or(RepoError::NotFound)?; // 何もロックしていない
in_tx.update(order.id, changes).await?;
tx.commit().await?;
```

フックの中でロックすると、トランザクションの中で呼んだすべての保存で、決まりを守れます。フックに渡される `ctx` は同じトランザクションの中なので、ロックはそれが終わるまで続きます。トランザクションの外では、行を書く前にロックが外れます。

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
    let current = ctx
        .repo::<OrdersDome>()
        .find()
        .filter(orders::Column::Id.eq(before.id))
        .lock_exclusive()
        .first()
        .await?;
    match current {
        Some(order) if !order.title.starts_with("closed") => Ok(()),
        _ => Err(RepoError::Forbidden),
    }
}
```

- ここで読んだ行で判断してください。フックに渡される `before` は、ロックする前に読んだ行です。
- `find` には `can(View)` と `row_access(View)` がかかります。利用者に見えない行は返らず、ロックされたとは限りません。それでも `row_access(Edit)` の中なら更新はできるので、**行が返ったことを必ず確かめてください**。利用者に見えない行をロックするときは、`ctx.conn()` で読みます。
- PostgreSQL は、DB のロールがその表の少なくとも1列に `UPDATE` 権限を持たないと、ロックを拒否します。
- 返らない行も、ロックされることがあります。その行の保存は、このトランザクションが終わるまで待ちます。対象が決まっているときは、主キーで絞ってください。
  - PostgreSQL では、`offset` で飛ばした行もロックされます。
  - MySQL は、結果を探すために読んだ行をロックします。並び順に合う索引が無いと、`limit`・`offset` で外れた行もロックされます。REPEATABLE READ（MySQL の既定）では、索引があっても `offset` で飛ばした行が、条件に合う索引が無ければ `row_access` などの条件で外れた行も、ロックされます。
- SQLite には行のロックが無く、`lock_exclusive` は何もロックしません。読んでから書くトランザクションは `begin_immediate`（下記）で始めてください。

ロックしないと、別のトランザクションが同時に動いたときに、次のことが起こりえます。

- `row_access` の外に出たばかりの行の更新が通る。行が削除されていれば（論理削除でも）`NotFound`。
- フックと observer に渡る「変更前の行」が古い。更新が、別のトランザクションが変えたばかりの値を「今と同じ」と見て書かない（`update`・`select`・子の `update` など）。`update_if` で、保存のたびに変わる値（バージョンなど）を条件にするか、先にロックすれば防げます。「下書きの間だけ」のような条件では、変わった後の行も条件に合えば防げません。
- 利用者が送っていない外部キーが `invalid_ref` になる。別のトランザクションが、その外部キーを、利用者に見えない行に変えたばかりのとき。取り消して、行を読み直してから、もう一度保存してください。
- 外部キーの相手や関連の親が、確かめた後に、利用者の範囲の外へ出る。保存は通ります。防ぐには、先にその行をロックしてください。
- 別のトランザクションが別の親へ移したばかりの子や中間テーブルの行を、元の親の関連から更新できる。行は、移った先の親に付いたままです。防ぐには、先にその行をロックしてください。
- `before_delete` で数えた後に子が増える。子を足している間に、親が論理削除される。外部キー制約が止めるのは、行を消す削除だけです。
- 同じ親への2つの `sync` の結果が混ざる。

順番に動かしたいときは、それぞれのトランザクションの最初の読み取りで、親をロックしてください。MySQL では、次の点にも気を付けてください。

- 先に何かを読んだトランザクションの中の操作には、行が、その最初の読み取りの時点の内容に見えます。READ COMMITTED（[準備](#1-準備)）なら、最新の内容に見えます。
- 外部キー制約があると、「子を足してから同じ親を更新する」トランザクションが2つ重なったときに、デッドロックになります。先に親をロックすれば避けられます。

### DB ごとの注意

注文と明細の件数のように、いくつかの読み取りを同じ時点の内容でそろえるときは、分離レベルを指定して始めます。トランザクションの中と SQLite ではエラーになります。

```rust
let tx = ctx.begin_with(sea_orm::IsolationLevel::RepeatableRead).await?;
let rows = tx.repo::<OrdersDome>().find().with_count(OrdersDome::ITEMS).all().await?;
tx.commit().await?;
```

MySQL では、操作を途中で打ち切った（`tokio::time::timeout` や `select!` などで future を破棄した）トランザクションは、`rollback` を待たずに捨ててください。sqlx-mysql（0.9.1 で確認）は、文の実行中に打ち切られると接続の状態を見失うことがあり、`rollback` が戻らなくなることがあります。`begin` の途中で打ち切っても、Tokio の上なら問題ありません。ほかの非同期ランタイムでは、次の人の保存が消えることがあるので、`begin` は最後まで待ってください。

SQLite では、書き込みは、別の接続が書き終わるのを待ちます（busy timeout まで。既定は5秒）。`begin` で始めたトランザクションが書き込みのロックを取るのは、最初に書くときです。それまでに何かを読んでいて、その後に別の接続が書いていると、待たずに `database is locked` で失敗します。保存は書く前に行を読むので、保存するトランザクションは `begin_immediate` で始めてください。

```rust
let tx = ctx.begin_immediate().await?;
let current = tx.repo::<OrdersDome>().get(order.id).await?;
// decide from `current`, then save through `tx`
tx.commit().await?;
```

PostgreSQL と MySQL では `begin` と同じです。このトランザクションがロックを持っている間は、フックの中でも、その `Context` で書いてください。別の接続からの書き込みは、ロックが外れるのを待ちます。

## 9. 削除と復元

| メソッド | `SoftDelete` | `HardDelete` |
|---|---|---|
| `delete(id)` | フラグを「削除済み」の値にする | 行を消す |
| `purge(id)` | 行を消す（論理削除した行も） | 行を消す |
| `restore(id)` | 削除した行のフラグを「使用中」の値に戻す | エラー |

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

この数え方には、利用者に見えない明細も入ります（`ctx.repo` で数えると入りません）。明細は論理削除の表なので、削除済みの行は条件で除きます。除かないと、`delete_all` で明細を消した後も親を削除できません。数えた直後に、別のトランザクションが明細を足すことはあります。それで困るなら、この削除の前と、明細を足す所の両方で、先に注文をロックしてください（[8章](#行をロックする)）。

子と一緒に親を削除するときは、同じトランザクションで先に子を外します。**すでに論理削除した親を `purge` するときは、この方法は使えません。** 関連の操作は、削除済みの親では `NotFound` になります。子の Repo で外部キーを条件に読み、1行ずつ消してください。子が論理削除の表なら、`with_deleted()` を付けて読み、`purge` で消します。`delete` では行が残り、削除済みの子には `NotFound` になります。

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

### 行を戻す

`restore(id)` は、論理削除した行を戻して返します。

```rust
let restored = orders.restore(order.id).await?;
```

- 権限は `delete` と同じです。注文を消せる人は、戻すこともできます。削除されていない行は `NotFound` です。同時に2回戻しても、成功するのは1回だけで、もう一方は `NotFound` です（`delete` も同じ）。
- 主キーが外部キーを兼ねる hasOne の行や、`post_tags(post_id, tag_id)` のような複数列の主キーの行は、削除した後も主キーが使われたままなので、`insert` で足し直せません。`restore` で戻してください。
- 消している間に、`unique` の値（注文のコードなど）を別の行が使っていれば、コード `unique` の `Validation` になり、行は削除されたままです。
- `before_restore` と `after_restore` を呼びます。保存のフック、`validate`、参照先の確かめは動きません（ほかの列は変わらないため。戻すと値が変わる生成列の外部キーだけは、参照先を確かめます）。`after_delete` で注文の在庫を戻しているなら、`after_restore` でもう一度引き当ててください。
- 子は戻しません（`delete` も子を消さないため）。アプリが一緒に消したのなら、同じトランザクションで戻してください。どの子を親と一緒に消したかは残らないので、先に消した子と区別するなら、アプリで印を残します。

## 10. リクエストの値を保存する

`patch` は、1行分の列の名前と値（`serde_json::Map`）を、1段目の検証をしながら ActiveModel にします。値は、Model の `Deserialize` で読みます（[3章](#列の-json-の形)）。保存はしません。追加は `insert`、更新は `update` で保存します。

```rust
let mut columns = Map::new();
columns.insert("title".into(), json!("Third"));
let am = orders.patch(Some(order.id), &columns).await?; // コードで `am` の列を足しても、変えてもよい
let saved = orders.update(order.id, am).await?;
```

`None` は追加、`Some(id)` は更新です。更新では、主キーを列に含めません（`patch` が `am` に入れます）。追加で主キーの列を受け取るのは、文字列の主キーと複数列の主キーだけです。送らなかった列はそのまま残り、`null` は NULL にします。

行が変わっていないときだけ保存するには、`update_if` に条件を渡します。偽なら `Conflict` を返します。行は読み直しません。

```rust
let am = orders.patch(Some(order.id), &columns).await?;
let saved = orders
    .update_if(order.id, am, orders::Column::Modified.eq(read_at))
    .await?;
```

**キーはすべて列の、JSON での名前です。** 値がどんな形でも、関連や指定とはみなしません。リクエストは、呼ぶ前にアプリが分けます。`patch` には行の列だけを渡し、読んだときの更新日時は `update_if` の条件にします。関連は、行の保存の後に [7章](#7-書く)の操作で保存します。一緒に確定するものは同じトランザクションで呼びます。関連の名前や、列に無い名前は `unknown`、`modified` は `read_only` の項目エラーになるので、送られた値が黙って捨てられることはありません。

年が（UTC で）1〜9999 の外にある日付・日時、うるう秒の `23:59:60`、数値の列の NaN と無限大（`deserialize_with` で文字列から作ったときなど）、NUL 文字を含む文字列・JSON は、保存できない DB があるため `type` のエラーになります。MySQL の `TIMESTAMP` に入らない日時も同じです（[1章](#列の型)）。Rust の `Decimal` に入らない桁数（28桁ほどまで）の小数も、丸めずに `type` のエラーにします。ただし、JSON の列に入れる自分の型の中の `Decimal` は、serde が丸めます。桁を落とせない値は `String` で持ってください。JSON の列では、配列とオブジェクトの入れ子が100段（MySQL の上限）を超える値も `type` です。自分の型の `Vec` は、それ自体も1段に数えます。`$serde_json::private::RawValue` か `$serde_json::private::Number` というキーのあるオブジェクトも `type` です（serde_json が内部で使う名前で、DB から読み直せないことがあるため）。自分の型が、書いた JSON を読み直せない値も `type` です（`skip_serializing_if` を付けて `default` を付けていない項目など）。ただし、次の2つでは SeaORM が panic します。読めても書けない値（`skip_serializing` を付けた enum の選択肢など）と、自分の型の `Vec` で、列に `deserialize_with` があるか、`Vec` を `DeriveValueType` の型で包んでいるときの、読み直せない値です。後のほうは、`Vec` を `FromJsonQueryResult` の型で包めば `type` になります。エラーなしで別の値に読み直される書き方は、見つけられません。`default = "yes"` と `skip_serializing_if = "is_false"` を付けた `bool` は、`false` を送っても `true` に戻ります。省く値と `default` の値を同じにしてください。Rust のコードで入れた値には、この確かめは働きません。`patch` が確かめるのは、この章と [1章](#列の型)に書いたものだけです。ほかの理由で DB が断る値は、`patch` を通っても、保存で `Db` エラーになります。

空文字は、NULL を許す列でも、そのまま空文字で保存します。`required` になるのは、値が無いか null のときだけです。空の件名を断るなら、`OrdersDome` のように `validate` に書いてください（[3章](#3-dome)）。空欄を空文字で送る画面で、その列を NULL にしたいときは、`patch` を呼ぶ前に null に変えてください。`unique` に入れた任意のメールアドレスや、「選択なし」を選べる任意の外部キーなどです。外部キーの空文字は、文字列のキーなら `invalid_ref`、ほかの型なら `type` のエラーになります。enum の空文字は `invalid_choice` です。

Entity に書いた長さより長い文字列は、`max_length` のエラーになります。長さの無い `String` は確かめません（[1章](#列の型)）。`Text` の列の上限は、MySQL では 65,535 バイトで、PostgreSQL と SQLite にはありません。MySQL のもっと長い型は、sea-orm-cli が書き出すとおり、Entity に型の名前を書いてください。`#[sea_orm(column_type = "custom(\"MEDIUMTEXT\")")]` のほか、`LONGTEXT` と `TINYTEXT` が使えます。上限はその型のものになります。

ほかの型は、次のように確かめます。

- 小数: Entity に書いた桁より多ければ、丸めずに `decimal_places`・`max_digits` のエラーにします。末尾の 0 は数えません。小数点のある JSON の数値が正確なのは、15桁までです。JSON を読むアプリの側で `f64` になるためで、それより長い数値は、`patch` に届く前にエラーなしで変わることがあります。`u64` の最大（18446744073709551615）を超えるか、`i64` の最小を下回る整数も同じです。文字列で送ってください（`to_json` も `Decimal` を文字列で返します）。
- 時刻・日時: マイクロ秒に切り捨てます。
- バイト列: Entity に書いた長さを超えると `max_length` のエラーになり、`params` に `"unit": "bytes"` が付きます。`BLOB` の上限は、MySQL では 65,535 バイトです。`custom("TINYBLOB")`・`custom("MEDIUMBLOB")`・`custom("LONGBLOB")` の上限は、その型のものです。sea-orm-cli は `BLOB` を `Binary(255)` と書き出すので、255 という長さは `BLOB` とみなし、255 バイトでは断りません。
- enum: JSON での名前のどれか。ほかの値は `invalid_choice` のエラーになり、`params` の `choices` に選択肢が付きます。
- 配列: 誤りのある要素の1つが、その列のエラーになり、`params` の `index` に位置（0 から）が付きます。型の違う要素があればその最初のもの、無ければ、長さなどの上限を超えた最初の要素です。

型の誤りは `type` のエラーです。`params` の `detail` に、`invalid type: string "3", expected i32` のような serde の文が付きます。自分で書いた `deserialize_with` のエラー文もここに入ります。

NULL を許さない列を省いて追加すると `required` のエラーになります。Entity に `#[sea_orm(default_value = 0)]` のような DB の既定値を書いた列は、省けます。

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

利用者が外部キーを書ける場合、`patch` はその値を必須にします（NULL を許す列を除く）。それを関連の `insert` に渡すと、親と違う値は `ManagedColumn`（アプリの間違いを表すエラー）になります。利用者が親を選ぶ画面では、子の Repo（`ctx.repo::<OrderItemsDome>()`）で保存し、親への belongsTo を子の Dome に宣言してください。保存のときに親を確かめます。

書けない列の入力は、フックが上書きする予定でも断ります。読み取り専用の列は `read_only`、隠した列は `unknown` です。フォームが今と同じ値だけを送った場合、更新は何も書きません（[7章](#7-書く)）。

**フォームからは受け取らず、コードで変える列**　申請の状態のような列です。`column_access` の `read_only` は、アプリのコードが書く値にも効くので、承認の処理も `Forbidden` になります。代わりに、Entity の列に `#[serde(skip_deserializing)]` を付けます。`patch` は `read_only` で断り、行の JSON と Schema には出て、コードからは書けます。

```rust
// Entity の中
#[serde(skip_deserializing)]
pub status: String,

// 追加する所
let mut am = requests.patch(None, &columns).await?;
am.status = Set("pending".into());
let request = requests.insert(am).await?;

// 承認する所
let approved = requests::ActiveModel {
    status: Set("approved".into()),
    ..Default::default()
};
let request = requests.update(request.id, approved).await?;
```

誰に対しても同じように効きます。列の型には `Default` が要ります。`DomeConfig::default` は使えないので、最初の値はコードか `before_save` で入れます。人によって変えるなら `column_access` に書き、承認の処理の `Context` にだけ `with_extension` で印を入れて、その印があるときに許します。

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

## 11. フックと observer

| フック | 呼ばれるとき |
|---|---|
| `before_find` | 行を読む前。条件と並びを足す |
| `before_save` | 権限・対象の行・列・条件を確かめた後、検証の前。書く値を変えるか、`Err(RepoError::Forbidden)` で断る |
| `after_save` | 書き込みの後（observer の前） |
| `before_delete` | `row_access(Delete)` の中で行を見つけた後。`Err(RepoError::Forbidden)` で断る。まだ使われているときは `Restricted` |
| `after_delete` | 削除と purge の後（observer の前） |
| `before_restore` | `row_access(Delete)` の中で、削除した行を見つけた後。`Err(RepoError::Forbidden)` で断る |
| `after_restore` | 行を戻した後（observer の前） |

`validate`（すべての保存の業務の決まり）はフックではありませんが、同じ順番の中で呼ばれます。保存は、論理削除のフラグに削除済みの値を渡されていれば、利用者が誰でも最初に `ManagedColumn` で断ります。その後は次の順に進みます。

1. `can(Add)` または `can(Edit)`。
2. 更新なら、`row_access(Edit)`・論理削除・`before_find` の中で今の行を読む（無ければ `NotFound`）。
3. 呼び出し元が書く列を `column_access` で確かめる（今と同じ値でも）。
4. `update_if` の条件（偽なら `Conflict`）。更新で、どの値も今の行と同じなら、ここで終わる。
5. `before_save`。
6. 追加で決まっていない主キーに `new_key` の値を入れ、`validate`・参照先・一意を確かめる。`before_save` が入れた値も対象。
7. 書き込み。`created`・`modified` は cakedome が入れる。更新では、4 の条件をもう一度確かめる。DB が値を入れた外部キーの参照先は、書いた直後に確かめる。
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

`before_save` が入れた値には `column_access` を当てません。変更した利用者のような読み取り専用の列も、フックなら入れられます。その値は `Context` に入れた利用者から決め、別の入力の列から写さないでください。更新の主キーを変えるか、論理削除のフラグに削除済みの値を入れると、`ManagedColumn` です。呼び出し元かフックが入れた `created`・`modified` は、その値のまま書きます。書く列が無い更新は、5〜8 を何も行いません。`before_save` が `*am = before.clone().into()` のように行を元に戻し、`Set` の列が1つも残らなければ、`modified` の列の無い表では何も書かず、8 も行いません。`modified` の列があれば、その時刻を書いて、8 も行います。検証エラーを直して保存をやり直すと、`before_save` はもう一度呼ばれるので、DB の外への副作用を持たせないでください。

**SeaORM のフック**　Entity の `ActiveModelBehavior::before_save` では、値を変えないでください。書き込みの直前に動くので、そこで入れた値は、検証も権限の確かめも通りません。論理削除のフラグを戻すと、`delete` が成功を返すのに行が残ります。値を変える処理は `Dome::before_save` に書いてください。`ActiveModelBehavior` の `before_delete` と `after_delete` は、cakedome の削除では呼ばれません。使用中の行を消させない処理などは、`Dome::before_delete` に書いてください。

**フックと関連の操作**　行を保存すると、その行のフックだけが呼ばれます。関連の操作は、書いた子や中間テーブルの行のフックと observer を呼び、親のフックは呼びません。

**確定の後**　cakedome は確定の後のフックを持ちません。メールなどの通知は、トランザクションが確定した後にアプリが送ります。通知に失敗しても、確定した保存は取り消せません。監査の記録のように保存と一緒に取り消すべきものは、observer で記録します。

observer は、すべての Entity の保存と削除で、フックと同じトランザクションの中で呼ばれます。

```rust
struct AuditLog;

#[async_trait]
impl ChangeObserver for AuditLog {
    fn name(&self) -> &'static str {
        "audit"
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        tracing::info!(dome = change.dome, id = %change.id, kind = change.kind.as_str());
        Ok(())
    }
}
```

記録しない Entity があれば、`change.dome`（Dome の名前。既定では表の名前）を見て、先に返します。例: `if change.dome == "sessions" { return Ok(()); }`

`change.kind` は `Add`・`Edit`・`Delete`（purge も）・`Restore` です。`change.before` と `change.after` に、行が JSON で入ります。追加と `restore` に `before` は無く、削除に `after` はありません。`hidden` の列は入りません（パスワードなどを記録に残さないため）。そのため、隠した列だけが変わったときは、2つが同じ内容になります。その変更も記録するなら、すべての列を持つ変更前と変更後の行を受け取る `after_save` で比べてください。observer の中では SeaORM で直接書いてください。Repo を通して書くと、その書き込みでもう一度 observer が呼ばれます。

フックと observer は、保存を呼んだトランザクションの中で動きます。その中で文が失敗すると、フックがエラーを無視しても、保存は失敗します。トランザクションの外では、エラーの前に書いた行と記録は残ります。行と記録を必ずそろえるなら、保存をトランザクションで囲んでください（[8章](#8-トランザクションとロック)）。`before_find`・権限のメソッド・`finder`・仮想フィールドが書いたものも、その後で読み取りが失敗しても残ります。取り消すのはアプリです。

## 12. 文言

検証のエラーには `code`・`params`・`message` があります。既定の文言は英語で、表を渡すと変えられます。

```rust
registry.set_messages(&[("required", "必須です"), ("max_length", "{max} 文字以内")]);
```

キーと既定の型紙の一覧は `cakedome::messages::DEFAULTS` にあります。表に無いキーは既定の文言のままです。

## 13. Context に入れる値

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

## 14. Schema

`repo.schema().await?` で、1つの Entity の項目・外部キー・関連・権限を、今の利用者に合わせた `cakedome::schema::Schema` として取得できます。閲覧・追加・編集のどれかができる利用者に返し、どれもできなければ `Forbidden` です。行は読みません。一覧・追加・編集のどの画面でも同じものを返します。Schema の型は `Serialize` を実装していません。応答の JSON のキー名・型名・表示名はアプリが決めます。

| 項目 | 内容 |
|---|---|
| `entity` | Dome の名前と、主キーの列ごとの種類（`key`）と列名（`primary_key`）。列名は、`fields` に出る列だけ |
| `fields` | 読める列と、その後に仮想フィールド。`column_type` は SeaORM の `ColumnType` で、文字列の長さと小数の桁も持つ |
| `foreign_keys` | 保存のときに参照先を確かめる列。1列に1件で、相手の Dome と列を持つ |
| `relations` | 使える関連のすべて。登録順で、相手と、つなぐ列を持つ。`default_contain` には関係しない |
| `permissions` | 閲覧・追加・編集・削除ができるか |

- 項目の `insertable`・`updatable` は、`patch` が追加・編集でその列を受け付けるかを表します。文字列の主キーと複数列の主キーは `insertable` だけです。cakedome が管理する列、読み取り専用の列、仮想フィールドは、どちらも false です。true でも、値や保存が通ることは約束しません。`row_access(Edit)`・参照先の確かめ・検証は、保存のときに行います。
- `nullable` が false でも、既定値のある列は省いて追加できます。Schema は既定値の有無を持たないので、入力欄に必須の印を付けるなら、アプリで決めてください。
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
        ColumnType::Boolean => ("boolean", None),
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
        "choices": choices,
    }))
}
```

DB の `ENUM` の列の値は `ColumnType::Enum` の `variants` に、配列の要素の型は `ColumnType::Array` の中にあります。`variants` は DB の値なので、JSON での名前を変えた enum では、選択肢はアプリが自分の型から作ります。
