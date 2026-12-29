use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;
use std::sync::Arc;

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig, DomeEntity};
use cakedome::policy::{Action, ColumnAccess};
use cakedome::repo::{FindOptions, FindQuery, Loaded, PathFilter, RepoError};
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, ExprTrait,
    IdenStatic, Iterable, Order, QueryFilter,
};
use serde_json::{Value, json};

use super::{
    DECOY, link, links, new_part, new_thing, part, parts, seeded_part, seeded_thing, the_thing,
    thing, thing_input, things,
};
use crate::common::{Conventions, columns, registry};
use crate::operation_matrix::error;
use crate::support::{Log, create_table, db, fail_a_statement, goes_on};

mod owners {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "owners")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod tags {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "tags")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Plain,
    FailedTransaction,
    /// `can` of the Dome is false, for every action.
    Denied,
    CanFails,
    OutsideRowAccess,
    OutsideBeforeFind,
    Deleted,
    /// The id is of no row, and a list of rows is empty.
    NoRow,
    NullForeignKey,
    /// The column that the children and the links point at is NULL.
    NullJoinColumn,
    HiddenColumn,
    HiddenForeignKey,
    ReadOnlyColumns,
    /// `can(View)` of the associated Domes is false.
    RelatedDenied,
    /// `can` of the associated Domes is false for every other action.
    RelatedWriteDenied,
    /// Of the parts and the links, those that the operations give.
    RelatedHiddenColumns,
    /// The same, and their foreign keys.
    RelatedReadOnlyColumns,
    RelatedOutsideRowAccess,
    RelatedDeleted,
    /// The associated rows do not exist, and the ids given are of no row.
    NoRelated,
}

use State::*;

const STATES: [State; 20] = [
    Plain,
    FailedTransaction,
    Denied,
    CanFails,
    OutsideRowAccess,
    OutsideBeforeFind,
    Deleted,
    NoRow,
    NullForeignKey,
    NullJoinColumn,
    HiddenColumn,
    HiddenForeignKey,
    ReadOnlyColumns,
    RelatedDenied,
    RelatedWriteDenied,
    RelatedHiddenColumns,
    RelatedReadOnlyColumns,
    RelatedOutsideRowAccess,
    RelatedDeleted,
    NoRelated,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    All,
    First,
    Count,
    Subquery,
    IntoSelect,
    Scope,
    Chunk,
    WithDeleted,
    OnlyDeleted,
    Has,
    HasWhere,
    DoesntHave,
    FilterPathHas,
    FilterPathDoesntHave,
    OrderByOwner,
    OrderByOne,
    OrderByNamePath,
    OrderByOwnerPath,
    OrderByOnePath,
    WithCount,
    WithExists,
    ContainParts,
    ContainOne,
    ContainOwner,
    ContainTags,
    ContainDefault,
    ContainPath,
    ContainPathTags,
    Get,
    GetDetail,
    LoadParts,
    LoadWhere,
    LoadOwner,
    LoadTags,
    ToJson,
    ToJsonOne,
    Schema,
    Can,
    Columns,
    // The writes of the row itself.
    Insert,
    PatchNew,
    Update,
    UpdateIf,
    PatchOld,
    Touch,
    Delete,
    Purge,
    /// Of a deleted row in every state but `NoRow`.
    Restore,
    Select,
    Clear,
    // The association operations.
    AddPart,
    ChangePart,
    DeletePart,
    DeleteParts,
    ReleasePart,
    /// Of a thing without a part, unless that is deleted.
    AddOne,
    ChangeOne,
    DeleteOne,
    ReleaseOne,
    Attach,
    Detach,
    DetachAll,
    Sync,
    ChangeLink,
    /// Of the tag that is linked and a new one.
    AttachWith,
    SyncWith,
}

use Op::*;

const READS: [Op; 39] = [
    All,
    First,
    Count,
    Subquery,
    IntoSelect,
    Scope,
    Chunk,
    WithDeleted,
    OnlyDeleted,
    Has,
    HasWhere,
    DoesntHave,
    FilterPathHas,
    FilterPathDoesntHave,
    OrderByOwner,
    OrderByOne,
    OrderByNamePath,
    OrderByOwnerPath,
    OrderByOnePath,
    WithCount,
    WithExists,
    ContainParts,
    ContainOne,
    ContainOwner,
    ContainTags,
    ContainDefault,
    ContainPath,
    ContainPathTags,
    Get,
    GetDetail,
    LoadParts,
    LoadWhere,
    LoadOwner,
    LoadTags,
    ToJson,
    ToJsonOne,
    Schema,
    Can,
    Columns,
];

const WRITES: [Op; 11] = [
    Insert, PatchNew, Update, UpdateIf, PatchOld, Touch, Delete, Purge, Restore, Select, Clear,
];

const ASSOCIATION_WRITES: [Op; 16] = [
    AddPart,
    ChangePart,
    DeletePart,
    DeleteParts,
    ReleasePart,
    AddOne,
    ChangeOne,
    DeleteOne,
    ReleaseOne,
    Attach,
    Detach,
    DetachAll,
    Sync,
    ChangeLink,
    AttachWith,
    SyncWith,
];

// Groups of operations, for the patterns below.
macro_rules! own_rows {
    () => {
        All | First | Count | Subquery | IntoSelect | Scope | Chunk
    };
}
macro_rules! by_parts {
    () => {
        Has | HasWhere | DoesntHave | FilterPathHas | FilterPathDoesntHave
    };
}
macro_rules! by_related {
    () => {
        OrderByOwner | OrderByOne | OrderByNamePath | OrderByOwnerPath | OrderByOnePath
    };
}
macro_rules! with_parts {
    () => {
        WithCount | WithExists | ContainParts | ContainOne
    };
}
macro_rules! loads {
    () => {
        LoadParts | LoadWhere | LoadOwner | LoadTags
    };
}
// What reads no row and needs no `can`.
macro_rules! rowless {
    () => {
        ToJson | ToJsonOne | Columns
    };
}
macro_rules! adds {
    () => {
        Insert | PatchNew
    };
}
macro_rules! changes {
    () => {
        Update | UpdateIf | PatchOld
    };
}
macro_rules! association_writes {
    () => {
        AddPart
            | ChangePart
            | DeletePart
            | DeleteParts
            | ReleasePart
            | AddOne
            | ChangeOne
            | DeleteOne
            | ReleaseOne
            | Attach
            | Detach
            | DetachAll
            | Sync
            | ChangeLink
            | AttachWith
            | SyncWith
    };
}

const FIELDS: &str = "name owner_id";
const SCHEMA: &str = "name owner_id: owner parts only_part tags";

/// The outcome in `Plain`.
fn plain(op: Op) -> &'static str {
    match op {
        own_rows!() | by_related!() | WithDeleted | Has | HasWhere | FilterPathHas | Get => "1 row",
        OnlyDeleted | DoesntHave | FilterPathDoesntHave => "0 rows",
        with_parts!() | ContainOwner | ContainTags | ContainPathTags => "1 row, 1 related",
        ContainDefault | ContainPath | GetDetail => "1 row, parts 1, owner 1",
        loads!() => "1 related",
        ToJson | ToJsonOne | Columns => FIELDS,
        Schema => SCHEMA,
        Can => "true",
        adds!() | changes!() => "ok",
        Touch | Delete | Purge | Restore | Select | Clear => "ok",
        association_writes!() => "ok",
    }
}

/// The outcome when the row is outside the reach of the caller.
fn out_of_reach(op: Op) -> &'static str {
    match op {
        own_rows!() | WithDeleted | OnlyDeleted | by_parts!() => "0 rows",
        by_related!() => "0 rows",
        with_parts!()
        | ContainOwner
        | ContainTags
        | ContainPathTags
        | ContainDefault
        | ContainPath => "0 rows",
        Get | GetDetail => "not found",
        // They are given the rows.
        loads!() | rowless!() | Schema | Can => plain(op),
        // `row_access` and `before_find` do not limit what is added.
        adds!() => "ok",
        changes!() | Touch | Delete | Purge | Restore | Select | Clear => "not found",
        association_writes!() => "not found",
    }
}

/// The outcome when none of the associated rows is one the caller can use.
fn without_related(op: Op) -> &'static str {
    match op {
        own_rows!() | WithDeleted | OnlyDeleted | Get => plain(op),
        by_related!() => plain(op),
        Has | HasWhere | FilterPathHas => "0 rows",
        DoesntHave | FilterPathDoesntHave => "1 row",
        with_parts!() | ContainOwner | ContainTags | ContainPathTags => "1 row, 0 related",
        ContainDefault | ContainPath | GetDetail => "1 row, parts 0, owner 0",
        loads!() => "0 related",
        rowless!() | Schema | Can => plain(op),
        adds!() => "owner_id: invalid_ref",
        changes!() | Touch | Delete | Purge | Restore | Clear => "ok",
        Select => "owner: invalid_ref",
        AddPart | AddOne => "ok",
        ChangePart | DeletePart | ReleasePart => "not found",
        ChangeOne | DeleteOne | ReleaseOne | ChangeLink => "not found",
        DeleteParts | Detach | DetachAll => "ok",
        Attach | Sync => "tags 0: invalid_ref",
        AttachWith | SyncWith => "tags 0: invalid_ref, tags 1: invalid_ref",
    }
}

fn refused(op: Op, error: &'static str) -> &'static str {
    match op {
        own_rows!() | WithDeleted | OnlyDeleted | by_parts!() => error,
        by_related!() => error,
        with_parts!()
        | ContainOwner
        | ContainTags
        | ContainPathTags
        | ContainDefault
        | ContainPath => error,
        Get | GetDetail | Schema | Can => error,
        loads!() | rowless!() => plain(op),
        adds!() | changes!() | Touch | Delete | Purge | Restore | Select | Clear => error,
        association_writes!() => error,
    }
}

fn expected(op: Op, state: State) -> &'static str {
    match state {
        Plain => plain(op),
        FailedTransaction => match op {
            loads!() => "db",
            // They run no statement, only the methods of the Dome.
            rowless!() | Can => plain(op),
            own_rows!() | WithDeleted | OnlyDeleted | by_parts!() => "db",
            by_related!() => "db",
            with_parts!()
            | ContainOwner
            | ContainTags
            | ContainPathTags
            | ContainDefault
            | ContainPath => "db",
            Get | GetDetail | Schema => "db",
            adds!() | changes!() | Touch | Delete | Purge | Restore | Select | Clear => "db",
            association_writes!() => "db",
        },
        Denied if op == Can => "false",
        Denied => refused(op, "forbidden"),
        CanFails => refused(op, "app"),
        OutsideRowAccess | OutsideBeforeFind => out_of_reach(op),
        Deleted => match op {
            WithDeleted | OnlyDeleted => "1 row",
            Purge | Restore => "ok",
            own_rows!() | by_related!() | by_parts!() => out_of_reach(op),
            with_parts!()
            | ContainOwner
            | ContainTags
            | ContainPathTags
            | ContainDefault
            | ContainPath => out_of_reach(op),
            Get | GetDetail | loads!() | rowless!() | Schema | Can => out_of_reach(op),
            adds!() | changes!() | Touch | Delete | Select | Clear => out_of_reach(op),
            association_writes!() => out_of_reach(op),
        },
        NoRow => match op {
            loads!() => "0 related",
            ToJson => "0 rows",
            by_related!() => out_of_reach(op),
            own_rows!() | WithDeleted | OnlyDeleted | by_parts!() => out_of_reach(op),
            with_parts!()
            | ContainOwner
            | ContainTags
            | ContainPathTags
            | ContainDefault
            | ContainPath => out_of_reach(op),
            Get | GetDetail | ToJsonOne | Columns | Schema | Can => out_of_reach(op),
            adds!() | changes!() | Touch | Delete | Purge | Restore | Select | Clear => {
                out_of_reach(op)
            }
            association_writes!() => out_of_reach(op),
        },
        NullForeignKey => match op {
            ContainOwner => "1 row, 0 related",
            ContainDefault | ContainPath | GetDetail => "1 row, parts 1, owner 0",
            LoadOwner => "0 related",
            by_related!() => plain(op),
            own_rows!() | WithDeleted | OnlyDeleted | by_parts!() => plain(op),
            with_parts!()
            | ContainTags
            | ContainPathTags
            | Get
            | LoadParts
            | LoadWhere
            | LoadTags => plain(op),
            rowless!() | Schema | Can => plain(op),
            adds!() | changes!() | Touch | Delete | Purge | Restore | Select | Clear => plain(op),
            association_writes!() => plain(op),
        },
        NullJoinColumn => match op {
            Has | HasWhere | FilterPathHas => "0 rows",
            DoesntHave | FilterPathDoesntHave => "1 row",
            with_parts!() | ContainTags | ContainPathTags => "1 row, 0 related",
            ContainDefault | ContainPath | GetDetail => "1 row, parts 0, owner 1",
            LoadParts | LoadWhere | LoadTags => "0 related",
            by_related!() => plain(op),
            AddPart => "parts: invalid",
            AddOne => "only_part: invalid",
            Attach | Detach | Sync | AttachWith | SyncWith => "tags: invalid",
            ChangePart | DeletePart | ReleasePart => "not found",
            ChangeOne | DeleteOne | ReleaseOne | ChangeLink => "not found",
            DeleteParts | DetachAll => "ok",
            own_rows!() | WithDeleted | OnlyDeleted | ContainOwner | Get | LoadOwner => plain(op),
            rowless!() | Schema | Can => plain(op),
            adds!() | changes!() | Touch | Delete | Purge | Restore | Select | Clear => plain(op),
        },
        HiddenColumn => match op {
            ToJson | ToJsonOne | Columns => "owner_id",
            Schema => "owner_id: owner parts only_part tags",
            Insert | Update | UpdateIf => "forbidden",
            PatchNew | PatchOld => "name: unknown",
            OrderByNamePath => "UnknownPath(\"name\")",
            OrderByOwner | OrderByOne | OrderByOwnerPath | OrderByOnePath => plain(op),
            own_rows!() | WithDeleted | OnlyDeleted | by_parts!() => plain(op),
            with_parts!()
            | ContainOwner
            | ContainTags
            | ContainPathTags
            | ContainDefault
            | ContainPath => plain(op),
            Get | GetDetail | loads!() | Can => plain(op),
            Touch | Delete | Purge | Restore | Select | Clear => plain(op),
            association_writes!() => plain(op),
        },
        HiddenForeignKey => match op {
            ToJson | ToJsonOne | Columns => "name",
            Schema => "name: parts only_part tags",
            OrderByOwner | ContainOwner | LoadOwner | Select | Clear => "forbidden",
            OrderByOne | OrderByNamePath | OrderByOnePath => plain(op),
            OrderByOwnerPath => "UnknownPath(\"owner.id\")",
            ContainPath => "UnknownPath(\"owner\")",
            ContainDefault | GetDetail => "1 row, parts 1",
            Insert => "forbidden",
            PatchNew => "owner_id: unknown",
            own_rows!() | WithDeleted | OnlyDeleted | by_parts!() => plain(op),
            with_parts!()
            | ContainTags
            | ContainPathTags
            | Get
            | LoadParts
            | LoadWhere
            | LoadTags => plain(op),
            Can | changes!() | Touch | Delete | Purge | Restore => plain(op),
            association_writes!() => plain(op),
        },
        ReadOnlyColumns => match op {
            Insert | Update | UpdateIf | Select | Clear => "forbidden",
            PatchNew => "name: read_only, owner_id: read_only",
            PatchOld => "name: read_only",
            by_related!() => plain(op),
            own_rows!() | WithDeleted | OnlyDeleted | by_parts!() => plain(op),
            with_parts!()
            | ContainOwner
            | ContainTags
            | ContainPathTags
            | ContainDefault
            | ContainPath => plain(op),
            Get | GetDetail | loads!() | rowless!() | Schema | Can => plain(op),
            Touch | Delete | Purge | Restore => plain(op),
            association_writes!() => plain(op),
        },
        RelatedDenied => match op {
            OrderByOwner | OrderByOne | Has | HasWhere | DoesntHave => "forbidden",
            FilterPathHas => "UnknownPath(\"parts.name\")",
            FilterPathDoesntHave => "UnknownPath(\"parts\")",
            OrderByNamePath => plain(op),
            OrderByOwnerPath => "UnknownPath(\"owner.id\")",
            OrderByOnePath => "UnknownPath(\"only_part.name\")",
            ContainPath => "UnknownPath(\"parts\")",
            ContainPathTags => "UnknownPath(\"tags\")",
            with_parts!() | ContainOwner | ContainTags | loads!() => "forbidden",
            ContainDefault | GetDetail => "1 row",
            Schema => "name owner_id:",
            adds!() => "owner_id: invalid_ref",
            Select | Clear => "forbidden",
            association_writes!() => "forbidden",
            own_rows!() | WithDeleted | OnlyDeleted | Get | rowless!() | Can => plain(op),
            changes!() | Touch | Delete | Purge | Restore => plain(op),
        },
        RelatedWriteDenied => match op {
            association_writes!() => "forbidden",
            by_related!() => plain(op),
            own_rows!() | WithDeleted | OnlyDeleted | by_parts!() => plain(op),
            with_parts!()
            | ContainOwner
            | ContainTags
            | ContainPathTags
            | ContainDefault
            | ContainPath => plain(op),
            Get | GetDetail | loads!() | rowless!() | Schema | Can => plain(op),
            adds!() | changes!() | Touch | Delete | Purge | Restore | Select | Clear => plain(op),
        },
        RelatedHiddenColumns | RelatedReadOnlyColumns => match op {
            AddPart | ChangePart | AddOne | ChangeOne => "forbidden",
            ChangeLink | AttachWith | SyncWith => "forbidden",
            // Only these move a row, and the others set its foreign keys or leave them.
            ReleasePart | ReleaseOne if state == RelatedReadOnlyColumns => "forbidden",
            ReleasePart | ReleaseOne | DeletePart | DeleteParts | DeleteOne => plain(op),
            Attach | Detach | DetachAll | Sync => plain(op),
            OrderByOnePath if state == RelatedHiddenColumns => "UnknownPath(\"only_part.name\")",
            FilterPathHas if state == RelatedHiddenColumns => "UnknownPath(\"parts.name\")",
            by_related!() => plain(op),
            own_rows!() | WithDeleted | OnlyDeleted | by_parts!() => plain(op),
            with_parts!()
            | ContainOwner
            | ContainTags
            | ContainPathTags
            | ContainDefault
            | ContainPath => plain(op),
            Get | GetDetail | loads!() | rowless!() | Schema | Can => plain(op),
            adds!() | changes!() | Touch | Delete | Purge | Restore | Select | Clear => plain(op),
        },
        RelatedOutsideRowAccess => match op {
            // Rows that the caller cannot see are not left out in silence.
            DeleteParts | ChangeOne | DeleteOne | ReleaseOne => "forbidden",
            DetachAll | Sync | SyncWith => "forbidden",
            by_related!() => without_related(op),
            own_rows!() | WithDeleted | OnlyDeleted | by_parts!() => without_related(op),
            with_parts!()
            | ContainOwner
            | ContainTags
            | ContainPathTags
            | ContainDefault
            | ContainPath => without_related(op),
            Get | GetDetail | loads!() | rowless!() | Schema | Can => without_related(op),
            adds!() | changes!() | Touch | Delete | Purge | Restore | Select | Clear => {
                without_related(op)
            }
            AddPart | ChangePart | DeletePart | ReleasePart | AddOne => without_related(op),
            Attach | Detach | ChangeLink | AttachWith => without_related(op),
        },
        RelatedDeleted | NoRelated => without_related(op),
    }
}

/// The `can` that the operation asks in `Plain`.
fn asked(op: Op) -> &'static str {
    match op {
        _ if op == Scope => "things.edit",
        own_rows!() | OrderByNamePath | WithDeleted | OnlyDeleted | Get | Can => "things.view",
        by_parts!() | with_parts!() | OrderByOne | OrderByOnePath => "parts.view things.view",
        ContainOwner | OrderByOwner | OrderByOwnerPath => "owners.view things.view",
        ContainTags | ContainPathTags => "links.view tags.view things.view",
        ContainDefault | ContainPath | GetDetail => "owners.view parts.view things.view",
        LoadParts | LoadWhere => "parts.view",
        LoadOwner => "owners.view",
        LoadTags => "links.view tags.view",
        rowless!() => "",
        Schema => {
            "links.view owners.view parts.view tags.view \
             things.add things.delete things.edit things.view"
        }
        adds!() => "owners.view things.add",
        changes!() | Touch => "things.edit",
        Delete | Purge | Restore => "things.delete",
        Select | Clear => "owners.view things.edit",
        AddPart | AddOne => "parts.add parts.view things.view",
        ChangePart | ReleasePart | ChangeOne | ReleaseOne => "parts.edit parts.view things.view",
        DeletePart | DeleteParts | DeleteOne => "parts.delete parts.view things.view",
        Attach => "links.add links.view tags.view things.view",
        Detach | DetachAll => "links.delete links.view tags.view things.view",
        Sync => "links.add links.delete links.view tags.view things.view",
        ChangeLink => "links.edit links.view tags.view things.view",
        AttachWith | SyncWith => "links.add links.edit links.view tags.view things.view",
    }
}

/// The `row_access` that the operation reads rows within in `Plain`.
fn limited_by(op: Op) -> &'static str {
    match op {
        _ if op == Scope => "things.edit",
        own_rows!() | OrderByNamePath | WithDeleted | OnlyDeleted | Get => "things.view",
        by_parts!() | with_parts!() | OrderByOne | OrderByOnePath => "parts.view things.view",
        ContainOwner | OrderByOwner | OrderByOwnerPath => "owners.view things.view",
        ContainTags | ContainPathTags => "links.view tags.view things.view",
        ContainDefault | ContainPath | GetDetail => "owners.view parts.view things.view",
        LoadParts | LoadWhere => "parts.view",
        LoadOwner => "owners.view",
        LoadTags => "links.view tags.view",
        rowless!() | Schema | Can => "",
        adds!() => "owners.view",
        changes!() | Touch | Clear => "things.edit",
        Delete | Purge | Restore => "things.delete",
        Select => "owners.view things.edit",
        AddPart => "things.view",
        // It looks for the row the thing already has.
        AddOne => "parts.view things.view",
        ChangePart | ReleasePart | ChangeOne | ReleaseOne => "parts.edit parts.view things.view",
        DeletePart | DeleteParts | DeleteOne => "parts.delete parts.view things.view",
        Attach => "links.view tags.view things.view",
        Detach | Sync => "links.delete links.view tags.view things.view",
        // It also takes the links whose tag the caller cannot see.
        DetachAll => "links.delete links.view things.view",
        ChangeLink | AttachWith | SyncWith => "links.edit links.view tags.view things.view",
    }
}

struct Settings {
    state: State,
    /// The calls of `can`.
    log: Log,
    /// The calls of `row_access`.
    rows: Log,
}

struct Things(Arc<Settings>);

type Parts = Other<parts::Entity>;
type Links = Other<links::Entity>;
type Owners = Other<owners::Entity>;
type Tags = Other<tags::Entity>;

impl Things {
    const OWNER: BelongsToOf<Self, Owners> = BelongsToOf::new("owner", things::Column::OwnerId);
    const PARTS: HasManyOf<Self, Parts, i64> =
        HasManyOf::new("parts", parts::Column::ThingCode).binding_key(things::Column::Code);
    const ONLY_PART: HasOneOf<Self, Parts, i64> =
        HasOneOf::new("only_part", parts::Column::ThingCode).binding_key(things::Column::Code);
    const TAGS: ManyToManyOf<Self, Links, Tags, i64> =
        ManyToManyOf::new("tags", links::Column::ThingCode, links::Column::TagId)
            .binding_key(things::Column::Code);
}

fn nothing() -> Condition {
    Condition::all().add(Expr::cust("1 = 0"))
}

#[async_trait]
impl Dome for Things {
    type Entity = things::Entity;

    fn initialize(e: DomeConfig<'_, things::Entity>) -> DomeConfig<'_, things::Entity> {
        e.conventions()
            .association(Self::OWNER)
            .association(Self::PARTS)
            .association(Self::ONLY_PART)
            .association(Self::TAGS)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["parts", "owner"]
    }

    async fn can(&self, _ctx: &Context, action: Action) -> Result<bool, RepoError> {
        self.0.log.push(format!("things.{}", action.as_str()));
        match self.0.state {
            CanFails => Err(RepoError::app("can")),
            state => Ok(state != Denied),
        }
    }

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        self.0.rows.push(format!("things.{}", action.as_str()));
        Ok(match self.0.state {
            OutsideRowAccess => nothing(),
            _ => Condition::all(),
        })
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<things::Entity>, RepoError> {
        let all = ColumnAccess::all();
        Ok(match self.0.state {
            HiddenColumn => all.hide(things::Column::Name),
            HiddenForeignKey => all.hide(things::Column::OwnerId),
            ReadOnlyColumns => all
                .read_only(things::Column::Name)
                .read_only(things::Column::OwnerId),
            _ => all,
        })
    }

    async fn before_find(
        &self,
        _ctx: &Context,
        query: &mut FindQuery<things::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        if self.0.state == OutsideBeforeFind {
            query.filter(nothing());
        }
        Ok(())
    }
}

/// The Dome of an associated table.
struct Other<E> {
    settings: Arc<Settings>,
    _entity: PhantomData<fn() -> E>,
}

impl<E> Other<E> {
    fn new(settings: &Arc<Settings>) -> Self {
        Self {
            settings: Arc::clone(settings),
            _entity: PhantomData,
        }
    }
}

#[async_trait]
impl<E: DomeEntity> Dome for Other<E> {
    type Entity = E;

    async fn can(&self, _ctx: &Context, action: Action) -> Result<bool, RepoError> {
        let table = E::default().table_name().to_string();
        self.settings
            .log
            .push(format!("{table}.{}", action.as_str()));
        Ok(match self.settings.state {
            RelatedDenied => action != Action::View,
            RelatedWriteDenied => action == Action::View,
            _ => true,
        })
    }

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        let table = E::default().table_name().to_string();
        self.settings
            .rows
            .push(format!("{table}.{}", action.as_str()));
        Ok(match self.settings.state {
            RelatedOutsideRowAccess => nothing(),
            _ => Condition::all(),
        })
    }

    async fn column_access(&self, _ctx: &Context) -> Result<ColumnAccess<E>, RepoError> {
        let mut access = ColumnAccess::all();
        for column in E::Column::iter() {
            access = match (self.settings.state, column.as_str()) {
                (RelatedHiddenColumns, "name" | "note") => access.hide(column),
                (RelatedReadOnlyColumns, "name" | "note" | "thing_code" | "tag_id") => {
                    access.read_only(column)
                }
                _ => access,
            };
        }
        Ok(access)
    }
}

/// One operation in one state. `id` is that of its thing, part, link, owner and tag, and the code of
/// the thing.
#[derive(Clone, Copy, Debug)]
struct Cell {
    op: Op,
    state: State,
    id: i64,
}

const NO_ROW: i64 = 900_000;
/// The first `id`. The keys the database gives to added rows do not reach it on PostgreSQL.
const FIRST: i64 = 1_000_000;
/// From the id of an owner or a tag to that of the one to `select` or `attach`.
const NEW: i64 = 1_000_000;

impl Cell {
    fn related(self) -> bool {
        match self.op {
            AddOne => self.state == RelatedDeleted,
            _ => self.state != NoRelated,
        }
    }

    fn thing(self) -> things::Model {
        things::Model {
            code: (self.state != NullJoinColumn).then_some(self.id),
            owner_id: match self.state {
                NullForeignKey => None,
                NoRelated => Some(NO_ROW),
                _ => Some(self.id),
            },
            is_active: self.state != Deleted && self.op != Restore,
            ..seeded_thing(self.id)
        }
    }

    // The id to give for an existing row and for one to point at.
    fn related_id(self) -> i64 {
        if self.state == NoRelated {
            NO_ROW
        } else {
            self.id
        }
    }

    fn new_id(self) -> i64 {
        if self.state == NoRelated {
            NO_ROW + 1
        } else {
            self.id + NEW
        }
    }
}

async fn insert_all<A: ActiveModelTrait + Send>(db: &DatabaseConnection, rows: Vec<A>)
where
    <A::Entity as EntityTrait>::Model: sea_orm::IntoActiveModel<A>,
{
    for rows in rows.chunks(200) {
        A::Entity::insert_many(rows.to_vec())
            .exec_without_returning(db)
            .await
            .unwrap();
    }
}

/// Every row, by the id of its cell.
type Rows = BTreeMap<i64, Vec<String>>;

async fn all_rows(db: &DatabaseConnection) -> Rows {
    let mut rows = Rows::new();
    let mut add = |id: i64, row: String| rows.entry(id).or_default().push(row);
    for row in things::Entity::find().all(db).await.unwrap() {
        // An added thing is named after its cell.
        let id = row.name.strip_prefix("new ").map(|id| id.parse().unwrap());
        add(id.unwrap_or(row.id), format!("{row:?}"));
    }
    for row in parts::Entity::find().all(db).await.unwrap() {
        add(row.thing_code.unwrap_or(row.id), format!("{row:?}"));
    }
    for row in links::Entity::find().all(db).await.unwrap() {
        add(row.thing_code, format!("{row:?}"));
    }
    for rows in rows.values_mut() {
        rows.sort();
    }
    rows
}

async fn call(ctx: &Context, cell: Cell) -> Result<String, RepoError> {
    let repo = ctx.repo::<Things>();
    let row = cell.thing();
    let id = if cell.state == NoRow { NO_ROW } else { cell.id };
    let given = if cell.state == NoRow {
        Vec::new()
    } else {
        vec![row.clone()]
    };
    let find = || repo.find().filter(the_thing(id));
    let rows = |n: usize| format!("{n} row{}", if n == 1 { "" } else { "s" });
    let related = |found: Vec<usize>| match found.first() {
        None => rows(0),
        Some(n) => format!("{}, {n} related", rows(found.len())),
    };
    let default = |row: &Loaded<things::Model>| {
        let mut text = rows(1);
        if let Ok(parts) = row.related(Things::PARTS) {
            text += &format!(", parts {}", parts.len());
        }
        if let Ok(owner) = row.related(Things::OWNER) {
            text += &format!(", owner {}", usize::from(owner.is_some()));
        }
        text
    };
    let fields = |json: &Value| {
        ["name", "owner_id"]
            .into_iter()
            .filter(|key| json.get(key).is_some())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let added_thing = || things::ActiveModel {
        name: Set(format!("new {}", cell.id)),
        owner_id: Set(match cell.state {
            NullForeignKey => None,
            _ => Some(cell.related_id()),
        }),
        ..new_thing(cell.id + NEW)
    };
    let renamed = || {
        let mut renamed: things::ActiveModel = seeded_thing(id).into();
        renamed.name = Set("renamed".to_string());
        for column in [
            things::Column::Code,
            things::Column::OwnerId,
            things::Column::IsActive,
            things::Column::Created,
            things::Column::Modified,
        ] {
            renamed.not_set(column);
        }
        renamed
    };
    let added_part = || parts::ActiveModel {
        name: Set("written".to_string()),
        ..new_part(cell.id + NEW)
    };
    let changed_part = || parts::ActiveModel {
        name: Set("written".to_string()),
        ..Default::default()
    };
    let changed_link = || links::ActiveModel {
        note: Set(Some("written".to_string())),
        ..Default::default()
    };
    let links_with = || {
        vec![
            (cell.related_id(), changed_link()),
            (cell.new_id(), changed_link()),
        ]
    };
    let key = thing(id);
    let parts = repo.has_many(Things::PARTS, key);
    let only_part = repo.has_one(Things::ONLY_PART, key);
    let owner = repo.belongs_to(Things::OWNER, key);
    let tags = repo.belongs_to_many(Things::TAGS, key);
    let ok = "ok".to_string();
    Ok(match cell.op {
        All => rows(find().all().await?.len()),
        First => rows(usize::from(find().first().await?.is_some())),
        Count => rows(find().count().await? as usize),
        Subquery => {
            let ids = find().subquery(things::Column::Id).await?;
            let found = things::Entity::find().filter(things::Column::Id.in_subquery(ids));
            rows(found.filter(the_thing(id)).all(&ctx.conn()).await?.len())
        }
        IntoSelect => {
            let select = find().into_select().await?;
            rows(select.all(&ctx.conn()).await?.len())
        }
        Scope => {
            let found = things::Entity::find().filter(repo.scope(Action::Edit).await?);
            rows(found.filter(the_thing(id)).all(&ctx.conn()).await?.len())
        }
        Chunk => {
            let mut chunks = find().chunk_by_id(10)?;
            rows(chunks.next_page().await?.map_or(0, |page| page.len()))
        }
        WithDeleted => rows(find().with_deleted().all().await?.len()),
        OnlyDeleted => rows(find().only_deleted().all().await?.len()),
        Has => rows(find().has(Things::PARTS).all().await?.len()),
        HasWhere => {
            let named = parts::Column::Name.eq("part");
            rows(find().has_where(Things::PARTS, named).all().await?.len())
        }
        DoesntHave => rows(find().doesnt_have(Things::PARTS).all().await?.len()),
        FilterPathHas => {
            let named = PathFilter::all().column("parts.name", |name| name.eq("part"));
            rows(find().filter_path(named).all().await?.len())
        }
        FilterPathDoesntHave => {
            let none = PathFilter::any().doesnt_have("parts", PathFilter::all());
            rows(find().filter_path(none).all().await?.len())
        }
        OrderByOwner => {
            let found = find().order_by_related(Things::OWNER, owners::Column::Id, Order::Asc);
            rows(found.all().await?.len())
        }
        OrderByOne => {
            let found = find().order_by_related(Things::ONLY_PART, parts::Column::Name, Order::Asc);
            rows(found.all().await?.len())
        }
        OrderByNamePath => {
            let found = find().order_by_path("name", Order::Asc);
            rows(found.all().await?.len())
        }
        OrderByOwnerPath => {
            let found = find().order_by_path("owner.id", Order::Asc);
            rows(found.all().await?.len())
        }
        OrderByOnePath => {
            let found = find().order_by_path("only_part.name", Order::Asc);
            rows(found.all().await?.len())
        }
        WithCount => {
            let found = find().with_count(Things::PARTS).all().await?;
            related(
                found
                    .iter()
                    .map(|row| row.count(Things::PARTS).unwrap() as usize)
                    .collect(),
            )
        }
        WithExists => {
            let found = find().with_exists(Things::PARTS).all().await?;
            related(
                found
                    .iter()
                    .map(|row| usize::from(row.exists(Things::PARTS).unwrap()))
                    .collect(),
            )
        }
        ContainParts => {
            let found = find().contain(Things::PARTS).all().await?;
            related(
                found
                    .iter()
                    .map(|row| row.related(Things::PARTS).unwrap().len())
                    .collect(),
            )
        }
        ContainOne => {
            let found = find().contain(Things::ONLY_PART).all().await?;
            related(
                found
                    .iter()
                    .map(|row| usize::from(row.related(Things::ONLY_PART).unwrap().is_some()))
                    .collect(),
            )
        }
        ContainOwner => {
            let found = find().contain(Things::OWNER).all().await?;
            related(
                found
                    .iter()
                    .map(|row| usize::from(row.related(Things::OWNER).unwrap().is_some()))
                    .collect(),
            )
        }
        ContainTags => {
            let found = find().contain(Things::TAGS).all().await?;
            related(
                found
                    .iter()
                    .map(|row| row.related(Things::TAGS).unwrap().len())
                    .collect(),
            )
        }
        ContainDefault => {
            let found = find().contain_default().all().await?;
            found.first().map_or_else(|| rows(0), default)
        }
        ContainPath => {
            let found = find().contain_path("parts").contain_path("owner");
            found.all().await?.first().map_or_else(|| rows(0), default)
        }
        ContainPathTags => {
            let found = find().contain_path("tags").all().await?;
            related(
                found
                    .iter()
                    .map(|row| row.related(Things::TAGS).unwrap().len())
                    .collect(),
            )
        }
        Get => {
            assert_eq!(repo.get(key).await?.id, id);
            rows(1)
        }
        GetDetail => default(&repo.get_detail(key).await?),
        LoadParts => {
            let found = repo.load(&given, Things::PARTS).await?;
            format!("{} related", found.values().flatten().count())
        }
        LoadWhere => {
            let named = |q: cakedome::association::LoadQuery<Parts>| {
                q.filter(parts::Column::Name.eq("part"))
            };
            let found = repo.load_where(&given, Things::PARTS, named).await?;
            format!("{} related", found.values().flatten().count())
        }
        LoadOwner => format!("{} related", repo.load(&given, Things::OWNER).await?.len()),
        LoadTags => {
            let found = repo.load(&given, Things::TAGS).await?;
            format!("{} related", found.values().flatten().count())
        }
        ToJson => {
            let given: Vec<_> = given.into_iter().map(Loaded::from).collect();
            let json = repo.to_json(&given).await?;
            json.first().map_or_else(|| rows(0), fields)
        }
        ToJsonOne => fields(&repo.to_json_one(&row.into()).await?),
        Schema => {
            let schema = repo.schema().await?;
            let names: Vec<_> = ["name", "owner_id"]
                .into_iter()
                .filter(|name| schema.fields.iter().any(|field| field.name == *name))
                .collect();
            let associations: Vec<_> = schema.relations.iter().map(|r| r.name.as_str()).collect();
            format!("{}: {}", names.join(" "), associations.join(" "))
                .trim_end()
                .to_string()
        }
        Can => repo.can(Action::View).await?.to_string(),
        Columns => {
            let access = repo.column_access().await?;
            let mut names = Vec::new();
            if access.can_read(things::Column::Name) {
                names.push("name");
            }
            if access.can_read(things::Column::OwnerId) {
                names.push("owner_id");
            }
            names.join(" ")
        }
        Insert => repo.insert(added_thing()).await.map(|_| ok)?,
        PatchNew => {
            let new = added_thing();
            let mut input = thing_input(cell.id + NEW);
            input["name"] = json!(new.name.unwrap());
            input["owner_id"] = json!(new.owner_id.unwrap());
            let am = repo.patch(None, &columns(input)).await?;
            repo.insert(am).await.map(|_| ok)?
        }
        Update => repo.update(key, renamed()).await.map(|_| ok)?,
        UpdateIf => {
            let unchanged = things::Column::Name.eq("thing");
            let updated = repo.update_if(key, renamed(), unchanged).await;
            updated.map(|_| ok)?
        }
        PatchOld => {
            let input = columns(json!({"name": "renamed"}));
            let am = repo.patch(Some(key), &input).await?;
            repo.update(key, am).await.map(|_| ok)?
        }
        Touch => repo.touch(key).await.map(|_| ok)?,
        Delete => repo.delete(key).await.map(|_| ok)?,
        Purge => repo.purge(key).await.map(|_| ok)?,
        Restore => repo.restore(key).await.map(|_| ok)?,
        Select => owner.select(cell.new_id()).await.map(|_| ok)?,
        Clear => owner.clear().await.map(|_| ok)?,
        AddPart => parts.insert(added_part()).await.map(|_| ok)?,
        ChangePart => {
            let changed = parts.update(part(cell.related_id()), changed_part()).await;
            changed.map(|_| ok)?
        }
        DeletePart => parts.delete(part(cell.related_id())).await.map(|_| ok)?,
        DeleteParts => parts.delete_all().await.map(|_| ok)?,
        ReleasePart => parts.nullify(part(cell.related_id())).await.map(|_| ok)?,
        AddOne => only_part.insert(added_part()).await.map(|_| ok)?,
        ChangeOne => only_part.update(changed_part()).await.map(|_| ok)?,
        DeleteOne => only_part.delete().await.map(|_| ok)?,
        ReleaseOne => only_part.nullify().await.map(|_| ok)?,
        Attach => tags.attach(vec![cell.new_id()]).await.map(|_| ok)?,
        Detach => tags.detach(vec![cell.related_id()]).await.map(|_| ok)?,
        DetachAll => tags.detach_all().await.map(|_| ok)?,
        Sync => tags.sync(vec![cell.new_id()]).await.map(|_| ok)?,
        ChangeLink => {
            let changed = tags.update_join(cell.related_id(), changed_link()).await;
            changed.map(|_| ok)?
        }
        AttachWith => tags.attach_with(links_with()).await.map(|_| ok)?,
        SyncWith => tags.sync_with(links_with()).await.map(|_| ok)?,
    })
}

fn context_in(db: &DatabaseConnection, state: State) -> (Context, Arc<Settings>) {
    let settings = Arc::new(Settings {
        state,
        log: Log::default(),
        rows: Log::default(),
    });
    let mut r = registry();
    r.add(Things(Arc::clone(&settings)));
    r.add(Parts::new(&settings)).conventions();
    r.add(Links::new(&settings)).conventions();
    r.add(Owners::new(&settings)).conventions();
    r.add(Tags::new(&settings)).conventions();
    r.verify();
    (Context::new(db.clone(), Arc::new(r)), settings)
}

async fn seed(db: &DatabaseConnection, cells: &[Cell]) {
    create_table(db, things::Entity).await;
    create_table(db, parts::Entity).await;
    create_table(db, links::Entity).await;
    create_table(db, owners::Entity).await;
    create_table(db, tags::Entity).await;
    let active = |cell: &Cell| cell.state != RelatedDeleted;
    insert_all(
        db,
        cells
            .iter()
            .map(|cell| things::ActiveModel::from(cell.thing()).reset_all())
            .collect(),
    )
    .await;
    let related: Vec<&Cell> = cells.iter().filter(|cell| cell.related()).collect();
    insert_all(
        db,
        related
            .iter()
            .map(|cell| parts::ActiveModel {
                is_active: Set(active(cell)),
                ..seeded_part(cell.id)
            })
            .collect(),
    )
    .await;
    insert_all(db, related.iter().map(|cell| link(cell.id)).collect()).await;
    let ids = cells.iter().map(|cell| cell.id);
    let (things, parts) = super::decoys(ids);
    insert_all(db, things).await;
    insert_all(db, parts).await;
    for added in [0, NEW] {
        insert_all(
            db,
            cells
                .iter()
                .map(|cell| owners::ActiveModel {
                    id: Set(cell.id + added),
                    is_active: Set(active(cell)),
                })
                .collect(),
        )
        .await;
        insert_all(
            db,
            cells
                .iter()
                .map(|cell| tags::ActiveModel {
                    id: Set(cell.id + added),
                    is_active: Set(active(cell)),
                })
                .collect(),
        )
        .await;
    }
}

async fn check(ops: &[Op]) {
    let db = db().await;
    let cells: Vec<Cell> = ops
        .iter()
        .flat_map(|&op| STATES.map(|state| (op, state)))
        .zip(FIRST..)
        .map(|((op, state), id)| Cell { op, state, id })
        .collect();
    seed(&db, &cells).await;
    let before = all_rows(&db).await;
    let mut wrong = Vec::new();
    let mut refused = Vec::new();
    for &cell in &cells {
        let Cell { op, state, .. } = cell;
        let expected = expected(op, state);
        let (ctx, settings) = context_in(&db, state);
        let result = if state == FailedTransaction {
            let tx = ctx.begin().await.unwrap();
            fail_a_statement(&tx).await;
            let result = call(&tx, cell).await;
            let _ = tx.rollback().await;
            result
        } else {
            call(&ctx, cell).await
        };
        let called = |log: &Log| {
            let calls: BTreeSet<String> = log.take().into_iter().collect();
            Vec::from_iter(calls).join(" ")
        };
        let calls = [called(&settings.log), called(&settings.rows)];
        if state == Plain {
            let names = ["can", "row_access"];
            for ((name, actual), expected) in
                names.iter().zip(&calls).zip([asked(op), limited_by(op)])
            {
                if actual != expected {
                    wrong.push(format!(
                        "{op:?} calls {name} of {actual:?}, not {expected:?}"
                    ));
                }
            }
        }
        let is_refused = result.is_err();
        let actual = result.unwrap_or_else(error);
        if actual != expected {
            wrong.push(format!("{op:?} in {state:?}: {actual:?}, not {expected:?}"));
        }
        if is_refused {
            refused.push(cell);
        }
    }
    let after = all_rows(&db).await;
    let decoys = |rows: &Rows| -> Vec<String> {
        let rows = rows.values().flatten();
        rows.filter(|row| row.contains(DECOY)).cloned().collect()
    };
    assert_eq!(decoys(&before), decoys(&after), "rows of another key");
    for cell in refused {
        let Cell { op, state, id } = cell;
        if before.get(&id) != after.get(&id) {
            wrong.push(format!("{op:?} in {state:?} is refused and changed rows"));
        }
        if state == FailedTransaction {
            continue;
        }
        let (ctx, _) = context_in(&db, state);
        let tx = ctx.begin().await.unwrap();
        let result = call(&tx, cell).await;
        assert!(result.is_err(), "{cell:?}: {result:?}");
        if !goes_on(&tx).await {
            wrong.push(format!(
                "{op:?} in {state:?} is refused and fails the transaction"
            ));
        }
        let _ = tx.rollback().await;
    }
    assert!(
        wrong.is_empty(),
        "{} cells differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[tokio::test]
async fn every_read_in_every_state() {
    check(&READS).await;
}

#[tokio::test]
async fn every_write_of_a_row_in_every_state() {
    check(&WRITES).await;
}

#[tokio::test]
async fn every_association_operation_in_every_state() {
    check(&ASSOCIATION_WRITES).await;
}
