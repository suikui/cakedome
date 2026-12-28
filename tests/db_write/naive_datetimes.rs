//! Datetime columns without an offset through the DB.

use cakedome::Context;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use chrono::{DateTime, NaiveDateTime, Timelike, Utc};
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, Schema};
use serde_json::json;

use crate::common::{PlainDome, columns};
use crate::support::{db, system_context};

mod shifts {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "shifts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub starts_at: DateTime,
        pub ends_at: Option<DateTime>,
        pub is_active: bool,
        pub created: DateTime,
        pub modified: Option<DateTime>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod stamps {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "stamps")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "Timestamp")]
        pub stamped_at: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

struct Shifts;

impl Dome for Shifts {
    type Entity = shifts::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, shifts::Entity>) -> DomeConfig<'_, shifts::Entity> {
        e.soft_deleted_when_false(shifts::Column::IsActive)
            .created_column(shifts::Column::Created)
            .modified_column(shifts::Column::Modified)
    }
}

/// Keeps local time in `created`, which cakedome does not manage.
struct LocalShifts;

fn local(hour: u32) -> NaiveDateTime {
    let day = chrono::NaiveDate::from_ymd_opt(2026, 10, 17).unwrap();
    day.and_hms_opt(hour, 0, 0).unwrap()
}

#[async_trait]
impl Dome for LocalShifts {
    type Entity = shifts::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut shifts::ActiveModel,
        mode: WriteMode,
        _before: Option<&shifts::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Add {
            am.created = Set(local(9));
        }
        Ok(())
    }
}

async fn create<E: EntityTrait>(db: &DatabaseConnection, entity: E) {
    let backend = db.get_database_backend();
    let mut sql = backend
        .build(&Schema::new(backend).create_table_from_entity(entity))
        .sql;
    if backend == DbBackend::MySql {
        sql = sql
            .replace(" datetime", " datetime(6)")
            .replace(" timestamp", " timestamp(6)");
    }
    db.execute_unprepared(&sql).await.unwrap();
}

fn context_of(db: &DatabaseConnection, dome: impl Dome<Entity = shifts::Entity>) -> Context {
    let mut r = Registry::new();
    r.add(dome);
    r.verify();
    system_context(db, r)
}

fn shift() -> shifts::ActiveModel {
    shifts::ActiveModel {
        starts_at: Set(local(9)),
        ..Default::default()
    }
}

fn assert_now(time: NaiveDateTime, from: DateTime<Utc>) {
    let to = Utc::now().naive_utc();
    assert!(from.naive_utc() <= time && time <= to, "{time}");
    assert_eq!(time.nanosecond() % 1_000, 0);
}

fn now() -> DateTime<Utc> {
    use chrono::SubsecRound;
    Utc::now().trunc_subsecs(6)
}

#[tokio::test]
async fn a_value_from_json_is_saved_compared_and_read_back() {
    let db = db().await;
    create(&db, shifts::Entity).await;
    let ctx = context_of(&db, Shifts);
    let repo = ctx.repo::<Shifts>();
    let input =
        json!({"starts_at": "2026-10-17T09:30:00.123456", "ends_at": "2026-10-17T18:00:00"});

    let am = repo.patch(None, &columns(input)).await.unwrap();
    let saved = repo.insert(am).await.unwrap();

    let read = repo.get(saved.id).await.unwrap();
    assert_eq!(read, saved);
    let from = shifts::Column::StartsAt.gte(local(9));
    assert_eq!(repo.find().filter(from).count().await.unwrap(), 1);
    let from = shifts::Column::StartsAt.gte(local(10));
    assert_eq!(repo.find().filter(from).count().await.unwrap(), 0);
    let row = repo.to_json_one(&read.into()).await.unwrap();
    assert_eq!(row["starts_at"], json!("2026-10-17T09:30:00.123456"));
    assert_eq!(row["ends_at"], json!("2026-10-17T18:00:00"));

    let same = json!({"starts_at": "2026-10-17T09:30:00.123456"});
    let am = repo.patch(Some(saved.id), &columns(same)).await.unwrap();
    assert_eq!(repo.update(saved.id, am).await.unwrap(), saved);
}

#[tokio::test]
async fn the_managed_times_are_the_utc_time() {
    let db = db().await;
    create(&db, shifts::Entity).await;
    let ctx = context_of(&db, Shifts);
    let repo = ctx.repo::<Shifts>();

    let from = now();
    let saved = repo.insert(shift()).await.unwrap();
    assert_now(saved.created, from);
    assert_eq!(saved.modified, Some(saved.created));

    let from = now();
    repo.touch(saved.id).await.unwrap();
    let touched = repo.get(saved.id).await.unwrap();
    assert_now(touched.modified.unwrap(), from);
    assert_eq!(touched.created, saved.created);

    let read_at = touched.modified.unwrap();
    let later = shifts::ActiveModel {
        ends_at: Set(Some(local(18))),
        ..Default::default()
    };
    let unchanged = shifts::Column::Modified.eq(read_at);
    let updated = repo.update_if(saved.id, later, unchanged).await.unwrap();
    assert!(updated.modified >= touched.modified);

    let from = now();
    repo.delete(saved.id).await.unwrap();
    let restored = repo.restore(saved.id).await.unwrap();
    assert_now(restored.modified.unwrap(), from);
}

#[tokio::test]
async fn a_managed_time_given_by_the_code_is_cut_to_microseconds() {
    let db = db().await;
    create(&db, shifts::Entity).await;
    let ctx = context_of(&db, Shifts);
    let given = local(9).with_nanosecond(123_456_789).unwrap();
    let am = shifts::ActiveModel {
        created: Set(given),
        ..shift()
    };
    let saved = ctx.repo::<Shifts>().insert(am).await.unwrap();
    assert_eq!(
        saved.created,
        local(9).with_nanosecond(123_456_000).unwrap()
    );
}

#[tokio::test]
async fn a_table_with_local_time_sets_its_times_in_before_save() {
    let db = db().await;
    create(&db, shifts::Entity).await;
    let ctx = context_of(&db, LocalShifts);
    let am = shifts::ActiveModel {
        is_active: Set(true),
        ..shift()
    };
    let saved = ctx.repo::<LocalShifts>().insert(am).await.unwrap();
    assert_eq!((saved.created, saved.modified), (local(9), None));
}

type Stamps = PlainDome<stamps::Entity>;

fn stamps_context(db: &DatabaseConnection) -> Context {
    let mut r = Registry::new();
    r.add(Stamps::new());
    r.verify();
    system_context(db, r)
}

#[tokio::test]
async fn a_timestamp_column_holds_a_utc_time_except_on_postgres() {
    let db = db().await;
    create(&db, stamps::Entity).await;
    let ctx = stamps_context(&db);
    let repo = ctx.repo::<Stamps>();
    let input = columns(json!({"stamped_at": "2026-10-17T09:30:00.123456+09:00"}));
    let am = repo.patch(None, &input).await.unwrap();
    // The driver refuses `DateTime<Utc>` for a PostgreSQL `timestamp`, where it is a naive one.
    if db.get_database_backend() == DbBackend::Postgres {
        let saved = repo.insert(am).await;
        assert!(matches!(saved, Err(RepoError::Db(_))), "{saved:?}");
        let sql = "INSERT INTO stamps (stamped_at) VALUES ('2026-10-17 00:30:00')";
        db.execute_unprepared(sql).await.unwrap();
        let read = repo.find().all().await;
        assert!(matches!(read, Err(RepoError::Db(_))), "{read:?}");
        return;
    }
    let saved = repo.insert(am).await.unwrap();
    let row = repo.get(saved.id).await.unwrap();
    let row = repo.to_json_one(&row.into()).await.unwrap();
    assert_eq!(row["stamped_at"], json!("2026-10-17T00:30:00.123456Z"));
}

#[tokio::test]
async fn patch_refuses_a_time_that_a_timestamp_of_mysql_does_not_hold() {
    let db = db().await;
    create(&db, stamps::Entity).await;
    let ctx = stamps_context(&db);
    let repo = ctx.repo::<Stamps>();
    let backend = db.get_database_backend();
    for (time, held) in [
        ("1969-12-31T23:59:59Z", false),
        ("1970-01-01T00:00:00.999999Z", false),
        ("1970-01-01T00:00:01Z", true),
        ("1970-01-01T09:00:01+09:00", true),
        ("2038-01-19T03:14:07.499999Z", true),
        ("2038-01-19T03:14:07.500000Z", false),
        ("2038-01-19T12:14:08+09:00", false),
        ("9999-12-31T23:59:59Z", false),
    ] {
        let input = columns(json!({ "stamped_at": time }));
        let patched = repo.patch(None, &input).await;
        if backend == DbBackend::MySql && !held {
            match patched {
                Err(RepoError::Validation(errors)) => {
                    assert_eq!(errors.0["stamped_at"][0].code, "type", "{time}");
                }
                other => panic!("{time}: {other:?}"),
            }
            continue;
        }
        let am = patched.unwrap();
        // The driver refuses `DateTime<Utc>` for a PostgreSQL `timestamp`.
        if backend != DbBackend::Postgres {
            let saved = repo.insert(am).await.unwrap();
            let sent = DateTime::parse_from_rfc3339(time).unwrap();
            assert_eq!(repo.get(saved.id).await.unwrap().stamped_at, sent, "{time}");
        }
    }
}
