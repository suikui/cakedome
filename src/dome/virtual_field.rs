//! Virtual fields: values a Dome computes per row, typed by their Rust value type.

use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;

use chrono::{DateTime, NaiveDate, Utc};
use sea_orm::EntityTrait;
use sea_orm::prelude::Decimal;

use crate::context::Context;
use crate::meta::{VirtualFieldMeta, VirtualKind};
use crate::repo::{RepoEntity, RepoError};

/// Future returned by the value function of a virtual field (`VirtualFn`).
pub type VirtualFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, RepoError>> + Send + 'a>>;

/// Type of the value function of a virtual field: an async function that computes the value of
/// one row. It has the shape of an association `Finder`.
///
/// A closure that captures nothing can be passed as well:
///
/// ```text
/// .virtual_field(Self::DOUBLED, |f| f.value(|_, row| Box::pin(async move { Ok(row.quantity * 2) })))
/// ```
pub type VirtualFn<E, T> =
    for<'a> fn(&'a Context, &'a <E as EntityTrait>::Model) -> VirtualFuture<'a, T>;

/// A virtual field of the Entity `E` whose value has the Rust type `T`: computed per row for the
/// JSON output and the display name of a target, typed in the schema and never written.
///
/// Declare it as a const of the Dome and register it with `DomeConfig::virtual_field`. It can be
/// passed to `ColumnAccess::hide`, `ColumnAccess::can_read` and `DomeConfig::display_field` like a
/// column of `E`. It is always read-only and cannot be used in conditions, ordering, association
/// keys or unique groups.
///
/// ```rust
/// # mod customers {
/// #     use sea_orm::entity::prelude::*;
/// #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
/// #     #[sea_orm(table_name = "customers")]
/// #     pub struct Model {
/// #         #[sea_orm(primary_key)]
/// #         pub id: i64,
/// #         #[sea_orm(column_type = "String(StringLen::N(50))")]
/// #         pub last_name: String,
/// #         #[sea_orm(column_type = "String(StringLen::N(50))")]
/// #         pub first_name: String,
/// #     }
/// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
/// #     pub enum Relation {}
/// #     impl ActiveModelBehavior for ActiveModel {}
/// # }
/// use cakedome::prelude::*;
///
/// struct CustomersDome;
///
/// impl CustomersDome {
///     const FULL_NAME: VirtualField<customers::Entity, String> = VirtualField::new("full_name");
/// }
///
/// fn full_name<'a>(_ctx: &'a Context, row: &'a customers::Model) -> VirtualFuture<'a, String> {
///     Box::pin(async move { Ok(format!("{} {}", row.last_name, row.first_name)) })
/// }
///
/// #[async_trait]
/// impl Dome for CustomersDome {
///     type Entity = customers::Entity;
///
///     fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
///         t.virtual_field(Self::FULL_NAME, |f| f.label("Full name").value(full_name))
///             .display_field(Self::FULL_NAME)
///     }
///
///     async fn column_access(
///         &self,
///         ctx: &Context,
///     ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
///         let access = ColumnAccess::all();
///         if ctx.identity().can("customers.view_name") {
///             return Ok(access);
///         }
///         Ok(access
///             .hide(customers::Column::LastName)
///             .hide(customers::Column::FirstName)
///             .hide(Self::FULL_NAME))
///     }
/// }
///
/// let mut registry = Registry::new(&[], &[]);
/// registry.add(CustomersDome);
/// registry.verify();
/// assert_eq!(registry.display_field_of::<customers::Entity>(), Some("full_name"));
/// ```
///
/// A virtual field of another Entity fails to compile:
///
/// ```compile_fail,E0271
/// # mod customers {
/// #     use sea_orm::entity::prelude::*;
/// #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
/// #     #[sea_orm(table_name = "customers")]
/// #     pub struct Model {
/// #         #[sea_orm(primary_key)]
/// #         pub id: i64,
/// #     }
/// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
/// #     pub enum Relation {}
/// #     impl ActiveModelBehavior for ActiveModel {}
/// # }
/// # mod orders {
/// #     use sea_orm::entity::prelude::*;
/// #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
/// #     #[sea_orm(table_name = "orders")]
/// #     pub struct Model {
/// #         #[sea_orm(primary_key)]
/// #         pub id: i64,
/// #     }
/// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
/// #     pub enum Relation {}
/// #     impl ActiveModelBehavior for ActiveModel {}
/// # }
/// # use cakedome::dome::VirtualField;
/// # use cakedome::policy::ColumnAccess;
/// const FULL_NAME: VirtualField<customers::Entity, String> = VirtualField::new("full_name");
///
/// let access = ColumnAccess::<orders::Entity>::all().hide(FULL_NAME);
/// ```
///
/// So does a value function that returns another type than `T`:
///
/// ```compile_fail,E0308
/// # mod customers {
/// #     use sea_orm::entity::prelude::*;
/// #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
/// #     #[sea_orm(table_name = "customers")]
/// #     pub struct Model {
/// #         #[sea_orm(primary_key)]
/// #         pub id: i64,
/// #     }
/// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
/// #     pub enum Relation {}
/// #     impl ActiveModelBehavior for ActiveModel {}
/// # }
/// # use cakedome::{Context, DefaultDome};
/// # use cakedome::dome::{VirtualField, VirtualFuture};
/// # use cakedome::registry::Registry;
/// const CAPTION: VirtualField<customers::Entity, String> = VirtualField::new("caption");
///
/// fn number<'a>(_ctx: &'a Context, _row: &'a customers::Model) -> VirtualFuture<'a, i32> {
///     Box::pin(async move { Ok(1) })
/// }
///
/// let mut registry = Registry::new(&[], &[]);
/// registry
///     .add(DefaultDome::<customers::Entity>::new())
///     .virtual_field(CAPTION, |f| f.value(number));
/// ```
///
/// And ordering a query by a virtual field:
///
/// ```compile_fail,E0277
/// # mod customers {
/// #     use sea_orm::entity::prelude::*;
/// #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
/// #     #[sea_orm(table_name = "customers")]
/// #     pub struct Model {
/// #         #[sea_orm(primary_key)]
/// #         pub id: i64,
/// #     }
/// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
/// #     pub enum Relation {}
/// #     impl ActiveModelBehavior for ActiveModel {}
/// # }
/// # use cakedome::dome::VirtualField;
/// # use sea_orm::{EntityTrait, QueryOrder};
/// const CAPTION: VirtualField<customers::Entity, String> = VirtualField::new("caption");
///
/// let query = customers::Entity::find().order_by_asc(CAPTION);
/// ```
pub struct VirtualField<E, T> {
    name: &'static str,
    _marker: PhantomData<fn() -> (E, T)>,
}

impl<E, T> VirtualField<E, T> {
    /// Creates the declaration from the name, also the JSON key.
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            _marker: PhantomData,
        }
    }

    /// Returns the name of the virtual field.
    pub const fn name(&self) -> &'static str {
        self.name
    }
}

// `derive` would require `Clone`, `Copy` and `Debug` of the type parameters.
impl<E, T> Clone for VirtualField<E, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<E, T> Copy for VirtualField<E, T> {}

impl<E, T> fmt::Debug for VirtualField<E, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VirtualField")
            .field("name", &self.name)
            .finish()
    }
}

mod sealed {
    /// The kind of a value type, without the digits of a decimal.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Base {
        String,
        Integer,
        BigInteger,
        Boolean,
        Date,
        DateTime,
        Decimal,
    }

    pub trait Sealed: Into<sea_orm::Value> {
        const BASE: Base;
        const NULLABLE: bool;
    }
}

use sealed::{Base, Sealed};

/// A value type of a virtual field: `String`, `i32`, `i64`, `bool`, `NaiveDate`,
/// `DateTime<Utc>`, `Decimal`, or an `Option` of one of them (nullable in the schema, `null` in
/// JSON for `None`).
///
/// Sealed: cannot be implemented outside cakedome. The JSON of a value has the shape of a column
/// of the same type.
pub trait VirtualType: Sealed + Send + Sync + 'static {}

macro_rules! virtual_types {
    ($($t:ty => $base:ident),* $(,)?) => {$(
        impl Sealed for $t {
            const BASE: Base = Base::$base;
            const NULLABLE: bool = false;
        }

        impl VirtualType for $t {}

        impl Sealed for Option<$t> {
            const BASE: Base = Base::$base;
            const NULLABLE: bool = true;
        }

        impl VirtualType for Option<$t> {}
    )*};
}

virtual_types! {
    String => String,
    i32 => Integer,
    i64 => BigInteger,
    bool => Boolean,
    NaiveDate => Date,
    DateTime<Utc> => DateTime,
    Decimal => Decimal,
}

/// Settings of one virtual field, received by the closure of `DomeConfig::virtual_field`.
pub struct VirtualFieldConfig<E: EntityTrait, T> {
    label: Option<String>,
    value: Option<VirtualFn<E, T>>,
    digits: Option<(u32, u32)>,
}

impl<E: EntityTrait, T> VirtualFieldConfig<E, T> {
    pub(super) fn new() -> Self {
        Self {
            label: None,
            value: None,
            digits: None,
        }
    }
}

impl<E: EntityTrait, T: VirtualType> VirtualFieldConfig<E, T> {
    /// Sets the display name.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Sets the function that computes the value of a row. Required.
    pub fn value(mut self, value: VirtualFn<E, T>) -> Self {
        self.value = Some(value);
        self
    }
}

impl<E: EntityTrait> VirtualFieldConfig<E, Decimal> {
    /// Sets the digits of a decimal, required for `Decimal`: the schema shows them and the JSON is
    /// padded to `scale` digits. The digits of a computed value are not checked.
    ///
    /// `DomeConfig::virtual_field` panics if `precision` is 0 or `scale` exceeds `precision`.
    pub fn decimal(mut self, precision: u32, scale: u32) -> Self {
        self.digits = Some((precision, scale));
        self
    }
}

impl<E: EntityTrait> VirtualFieldConfig<E, Option<Decimal>> {
    /// Sets the digits of a decimal, required for `Option<Decimal>`, as for `Decimal`.
    pub fn decimal(mut self, precision: u32, scale: u32) -> Self {
        self.digits = Some((precision, scale));
        self
    }
}

impl<E: RepoEntity, T: VirtualType> VirtualFieldConfig<E, T> {
    /// Checks the settings and builds the meta and the value with its type erased. `base_label` is
    /// the label dictionary entry of the name.
    pub(super) fn build(
        self,
        table: &str,
        name: &'static str,
        base_label: Option<&str>,
    ) -> (VirtualFieldMeta, TypedVirtual<E>) {
        let Some(value) = self.value else {
            panic!("{table}: virtual field {name} has no value");
        };
        let kind = match (T::BASE, self.digits) {
            (Base::String, _) => VirtualKind::String,
            (Base::Integer, _) => VirtualKind::Integer,
            (Base::BigInteger, _) => VirtualKind::BigInteger,
            (Base::Boolean, _) => VirtualKind::Boolean,
            (Base::Date, _) => VirtualKind::Date,
            (Base::DateTime, _) => VirtualKind::DateTime,
            (Base::Decimal, None) => {
                panic!("{table}: decimal virtual field {name} needs decimal(precision, scale)")
            }
            (Base::Decimal, Some((precision, scale))) => {
                if precision == 0 || scale > precision {
                    panic!(
                        "{table}: decimal virtual field {name} has decimal({precision}, {scale})"
                    );
                }
                VirtualKind::Decimal { precision, scale }
            }
        };
        let typed = TypedVirtual::new(name, value, &kind);
        let label = self
            .label
            .or_else(|| base_label.map(str::to_string))
            .unwrap_or_else(|| name.to_string());
        let meta = VirtualFieldMeta {
            name,
            label,
            kind,
            nullable: T::NULLABLE,
        };
        (meta, typed)
    }
}

pub(crate) use erased::TypedVirtual;

mod erased {
    use std::sync::Arc;

    use sea_orm::EntityTrait;
    use serde_json::Value as Json;

    use super::{VirtualFn, VirtualFuture, VirtualType};
    use crate::context::Context;
    use crate::marshal::value_to_json;
    use crate::meta::{FieldKind, VirtualKind};
    use crate::repo::RepoEntity;

    /// A registered virtual field of `E` with its value type erased. The registry holds them in
    /// registration order.
    pub(crate) struct TypedVirtual<E: EntityTrait> {
        pub(crate) name: &'static str,
        value: Arc<dyn ErasedValue<E>>,
    }

    impl<E: RepoEntity> TypedVirtual<E> {
        pub(crate) fn new<T: VirtualType>(
            name: &'static str,
            value: VirtualFn<E, T>,
            kind: &VirtualKind,
        ) -> Self {
            let kind = match *kind {
                VirtualKind::String => FieldKind::Text,
                VirtualKind::Integer => FieldKind::Integer,
                VirtualKind::BigInteger => FieldKind::BigInteger,
                VirtualKind::Boolean => FieldKind::Boolean,
                VirtualKind::Date => FieldKind::Date,
                VirtualKind::DateTime => FieldKind::DateTime,
                VirtualKind::Decimal { precision, scale } => {
                    FieldKind::Decimal { precision, scale }
                }
            };
            Self {
                name,
                value: Arc::new(Typed { value, kind }),
            }
        }
    }

    impl<E: EntityTrait> TypedVirtual<E> {
        /// Computes the value of `row` as JSON, in the shape of a column of the same type.
        pub(crate) fn json<'a>(
            &self,
            ctx: &'a Context,
            row: &'a E::Model,
        ) -> VirtualFuture<'a, Json> {
            self.value.json(ctx, row)
        }
    }

    trait ErasedValue<E: EntityTrait>: Send + Sync {
        fn json<'a>(&self, ctx: &'a Context, row: &'a E::Model) -> VirtualFuture<'a, Json>;
    }

    struct Typed<E: EntityTrait, T> {
        value: VirtualFn<E, T>,
        /// The column kind whose JSON shape the value takes.
        kind: FieldKind,
    }

    impl<E: RepoEntity, T: VirtualType> ErasedValue<E> for Typed<E, T> {
        fn json<'a>(&self, ctx: &'a Context, row: &'a E::Model) -> VirtualFuture<'a, Json> {
            let (value, kind) = (self.value, self.kind);
            Box::pin(async move { Ok(value_to_json(kind, value(ctx, row).await?.into())) })
        }
    }
}
