# cakedome

[English](README.md)

[SeaORM](https://www.sea-ql.org/SeaORM/) の上の ORM の層です。Entity の読み書きを、すべて権限の判定に通します。

`Dome` は1つの Entity を覆い、その設定・権限・検証・フックを持ちます。Entity の行の読み書きは、`ctx.repo::<D>()` が返す `Repo` を経て、すべて Dome を通ります。

[CakePHP](https://cakephp.org/) の ORM に着想を得ています。関連を持つテーブルのクラス、`contain` での関連の読み込み、リクエストの値を検証しながら Entity にすることを、型付きの宣言で Rust に書き直しました。

状態: 0.x。マイナーバージョンの間で API が変わることがあります。末尾の版でも、起動時の検査や、プロセスが落ちるのを防ぐ上限を足すことがあります。CHANGELOG に太字で書きます。

このリポジトリのコードは、テストと文書を含めて、すべて AI がメンテナーの指示で書いています。

## 特徴

- **読み書きは、必ず Dome の権限の判定を通ります。** `can` は操作をしてよいか、`row_access` はどの行を見たり変えたりできるか、`column_access` はどの列を読み書きできるかを決めます。`can` は必ず書きます（書かないとコンパイルエラーになります）。1行ごとの拒否は `before_save`・`before_delete` に書きます。バッチでも、判定を省く方法はありません。cakedome は利用者・役割・権限を持たず、これらのメソッドが `Context` からアプリの利用者を取り出して決めます。
- **キー。** 主キーは、整数（`i64`・`i32`・`u64`・`u32`）・`Uuid`・`String` の1列か、`(post_id, tag_id)` のような2〜12列の組です。関連は1列で結び、外部キーとその参照先（`binding_key` を含む）には同じ型を使います。文字列のキーは完全一致で比べるので、DB の列も同じ比べ方をする設定にしてください（MySQL では、照合順序が `utf8mb4_0900_bin` の `VARCHAR`）。DB ごとの設定はガイドにあります。
- **型付きの関連。** `BelongsToOf`・`HasManyOf`・`HasOneOf`・`ManyToManyOf` を、型付きの列で定数として宣言します。外部キーを間違えるとコンパイルが通りません。関連ごとに `IN` の1回のクエリ（多対多は2回。30,000 行を超えれば、30,000 行ごとに1回）で読み（`load`・`contain`）、関連で絞る・数える・並べることもできます（`has`・`with_count`・`order_by_related`）。利用者が選ぶ画面では、名前の文字列で指定できます（`contain_path`・`order_by_path`・`filter_path`）。行を保存しても関連には書き込みません。関連の操作は、アプリが1つずつ呼びます（`has_many(..).insert`・`belongs_to_many(..).sync`）。まとめるときはトランザクションの中で呼びます。子の操作に要るのは親の閲覧の権限だけで、親は書きません。
- **テーブルの扱い方。** 論理削除のフラグと作成・更新日時の列を、各 Dome が指定し、cakedome が管理します。列の名前からは推測しません。削除した行は、同じ権限の中で一覧にし（`only_deleted`・`with_deleted`）、戻せます（`restore`）。
- **JSON の入出力。** リクエストの値を ActiveModel にし、検証のエラーをコードと値（`required`、`max_length {max}` など）で返します。行は、読める列だけの JSON にします。既定の文言は英語で、表を渡せば訳せます。
- **フックと observer。** `before_find`・`before_save`・`after_save`・`before_delete`・`after_delete`・`before_restore`・`after_restore` と、すべての変更で呼ぶ observer。`before_save` で入れた値も、書く前に検証します。
- **仮想フィールド。** 2つの列から作る氏名のような、行ごとに計算する値を、Rust の型付きで宣言します。JSON に出します。列と同じく `column_access` に従い、隠したものは計算しません。DB には書きません。
- **条件付きの更新。** `update_if(id, changes, Column::Version.eq(3))` は、条件が成り立つときだけ更新します。書く瞬間にも条件を確かめます。楽観ロックにも、「下書きの間だけ」のような業務の条件にも使えます。
- **SQLite・PostgreSQL・MySQL。** テストは3つすべてで回しています。

## cakedome がすること・アプリが書くこと

cakedome がすること:

- すべての読み書きで権限を確かめます。`can`・`row_access`・`column_access` の答えは、1つの `Context` の中で使い回します。
- SeaORM で行を読み書きします。論理削除、作成・更新日時、条件付きの更新を扱います。アプリが始めたトランザクションの中でも動きます。自分からは始めません。
- 関連を読み、関連をまたいで絞り込みます。アプリが選んだ関連の操作を、所属と権限を確かめながら行います。
- リクエストの値を ActiveModel にし、行を JSON にします。どちらも Model の serde を使います。長さと桁を確かめ、入力のエラーは一度に全部を返します。一意と参照先は、保存のたびに確かめます。
- 起動のときに登録（関連のキー、既定値、Model の JSON）を確かめます。既定の `contain` の道のりは、使うときに確かめます。

アプリが書くこと:

- `Serialize` と `Deserialize` を付けた SeaORM の Entity（sea-orm-cli の `--with-serde both` で書き出せます）と、DB の表（migration）。使える列の型は[ガイド](docs/guide.ja.md#列の型)にあります。cakedome は表を作りません。重複してはいけない値には一意索引を付けてください。cakedome の確かめでは、別のトランザクションがこれから書く値は分かりません（[ガイド](docs/guide.ja.md#2-テーブルの設定)）。
- Entity ごとの Dome（`impl Dome`）。削除の方式・cakedome が入れる列・既定値・一意の組・関連・権限・検証・フックを書きます。共通の決まりは、各 Dome から呼ぶ関数か、同じ決まりの表で使い回す1つの Dome にまとめます。
- 利用者の型と、その利用者が何をしてよいか（`can`）。ログインしていない人を断るのも `can` の役目です。
- 起動のとき: `Registry` を作り、必要なら訳した文言（`set_messages`）と observer を足して、`verify()` を呼びます。
- リクエストごと: 使う DB の接続で `Context` を作り、利用者など、権限の判定が読む値を入れます（`with_extension`）。
- トランザクション。複数の操作をまとめるときと、フックも行を書く保存で使います。始めて、その Repo で操作を呼び、確定します。使わないと、エラーの前に書いたものは残ります（[ガイド](docs/guide.ja.md#8-トランザクションとロック)）。メールなどの通知は、確定の後にアプリが送ります。
- ORM の外のこと: HTTP、認証とセッション、`RepoError` を応答にすること、汎用の JSON API（欲しければ）。
- 行のロック。権限や条件を確かめてから書くまでの間に、別のトランザクションが行を変えると困る所で、`lock_exclusive` を使います（[ガイド](docs/guide.ja.md#行をロックする)）。
- 子が残っている親を削除してよいか。外部キー制約（断られた削除は `Restricted` になる）か `before_delete` で決めます。

## 例

```rust
use std::sync::Arc;

use cakedome::prelude::*;
use sea_orm::Set;
use sea_orm::entity::prelude::*;

/// The user of the request, a type of your own.
struct User {
    admin: bool,
}

/// Only admins delete, and nobody does anything without logging in.
fn allowed(ctx: &Context, action: Action) -> bool {
    ctx.extension::<User>()
        .is_some_and(|user| user.admin || action != Action::Delete)
}

struct CustomersDome;

#[async_trait]
impl Dome for CustomersDome {
    type Entity = customers::Entity;

    // Each Dome names its lifecycle and managed columns.
    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.soft_deleted_when_false(customers::Column::IsActive)
            .created_column(customers::Column::Created)
            .modified_column(customers::Column::Modified)
    }

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(allowed(ctx, action))
    }
}

struct OrdersDome;

impl OrdersDome {
    const CUSTOMER: BelongsToOf<Self, CustomersDome> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
}

#[async_trait]
impl Dome for OrdersDome {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.soft_deleted_when_false(orders::Column::IsActive)
            .created_column(orders::Column::Created)
            .modified_column(orders::Column::Modified)
            .association(Self::CUSTOMER)
    }

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(allowed(ctx, action))
    }
}

async fn run(db: DatabaseConnection) -> Result<(), RepoError> {
    let mut registry = Registry::new();
    registry.add(CustomersDome);
    registry.add(OrdersDome);
    registry.verify();
    let registry = Arc::new(registry);

    // One Context per request: who is asking, and which connection to use.
    let ctx = Context::new(db, registry).with_extension(User { admin: false });

    let customer = ctx
        .repo::<CustomersDome>()
        .insert(customers::ActiveModel {
            name: Set("Acme".into()),
            ..Default::default()
        })
        .await?;
    let orders = ctx.repo::<OrdersDome>();
    orders
        .insert(orders::ActiveModel {
            customer_id: Set(customer.id),
            title: Set("First order".into()),
            ..Default::default()
        })
        .await?;

    let rows = orders.find().contain(OrdersDome::CUSTOMER).all().await?;
    let json = orders.to_json(&rows).await?; // [{"id": 1, "title": …, "customer": {…}}]
    println!("{}", serde_json::to_string_pretty(&json).unwrap());
    Ok(())
}
```

`customers` と `orders` は、`is_active`・`created`・`modified` の列を持つ、ふつうの SeaORM の Entity に、`Serialize` と `Deserialize` を付けたものです。[`examples/basic.rs`](examples/basic.rs) が、そのまま動く完全なプログラムです。

使い方の手順（テーブルの設定・Dome・権限・読む・書く・トランザクション・削除・リクエストの値の保存・フック・文言）は [使い方](docs/guide.ja.md) にあります。

## 主な型

| | |
|---|---|
| `Dome` | Entity ごとの設定・権限（`can`・`row_access`・`column_access`）・検証・フック |
| `Repo` | Dome の Entity の行を、その権限を通して読み書きする。`ctx.repo::<D>()` が返す |
| `Registry` | すべての Dome。起動のときに1回作り、`verify()` で確かめる |
| `Context` | 1つのリクエストの接続と、利用者などアプリの値。`ctx.repo::<D>()` が `Repo` を返す |

## DB ごとの注意

- MySQL では、日時の列を `DATETIME(6)` にしてください。`TIMESTAMP`・`DATETIME` は秒に丸めるので、`modified` を条件にした `update_if` で、同じ秒の2つの保存を区別できません。`TIMESTAMP` には、2038年より後の日時も入りません。分離レベルは READ COMMITTED にしてください（[ガイド](docs/guide.ja.md#1-準備)）。
- SQLite には行のロックが無く、DB 全体で1つの書き込みのロックだけがあります。書き込みは、このロックが空くのを待ちます。保存するトランザクションは `begin_immediate` で始めてください。`begin` だと、別の接続が同時に書いたときに `database is locked` で失敗することがあります。

## 開発

`cargo test` は DB のテストを SQLite で回し、準備は要りません。`CAKEDOME_TEST_DB` を付けると、同じテストをビルドし直さずに PostgreSQL か MySQL で回します。テストごとに `cakedome_test_*` のスキーマか DB を作ります。

```sh
CAKEDOME_TEST_DB=postgres CAKEDOME_TEST_PG_URL=postgres://user:pass@localhost:5432/postgres \
cargo test --test 'db_*'
CAKEDOME_TEST_DB=mysql CAKEDOME_TEST_MYSQL_URL=mysql://root:pass@localhost:3306/mysql \
cargo test --test 'db_*'
```

## Issue と PR

Issue は歓迎します。PR は受け付けておらず、共同作業者だけが作れます。代わりに Issue を開いてください。返事に時間がかかることがあります。詳しくは [CONTRIBUTING.md](CONTRIBUTING.md) を、脆弱性の報告は [SECURITY.md](SECURITY.md) を見てください。

## ライセンス

[Apache License, Version 2.0](LICENSE-APACHE) と [MIT license](LICENSE-MIT) の、どちらかを選んで使えます。

あなたが明示しない限り、この crate に含めるために意図して送った貢献（Apache-2.0 のライセンスの定義による）は、追加の条件なしに、上の2つのライセンスで提供されます。
