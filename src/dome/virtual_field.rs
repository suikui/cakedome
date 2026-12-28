//! Virtual fields: values a Dome computes per row, typed by their Rust value type.

use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;

use sea_orm::EntityTrait;
use sea_orm::sea_query::ValueType;
use serde::Serialize;

use super::DomeEntity;
use crate::context::Context;
use crate::meta::VirtualFieldMeta;
use crate::repo::RepoError;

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
/// JSON output, typed in the schema and never written.
///
/// Declare it as a const of the Dome and register it with `DomeConfig::virtual_field`. It can be
/// passed to `ColumnAccess::hide` and `ColumnAccess::can_read` like a column of `E`. It is always
/// read-only and cannot be used in conditions, ordering, association keys or unique groups.
///
/// ```rust
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/doctest/entities.rs"));
/// # fn main() {
/// use cakedome::prelude::*;
///
/// struct AppUser {
///     sees_names: bool,
/// }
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
///     fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
///         e.virtual_field(Self::FULL_NAME, |f| f.value(full_name))
///     }
///
///     async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
///         Ok(ctx.extension::<AppUser>().is_some())
///     }
///
///     async fn column_access(
///         &self,
///         ctx: &Context,
///     ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
///         let access = ColumnAccess::all();
///         if ctx.extension::<AppUser>().is_some_and(|user| user.sees_names) {
///             return Ok(access);
///         }
///         Ok(access
///             .hide(customers::Column::LastName)
///             .hide(customers::Column::FirstName)
///             .hide(Self::FULL_NAME))
///     }
/// }
///
/// let mut registry = Registry::new();
/// registry.add(CustomersDome);
/// registry.verify();
/// let meta = registry.meta_of::<customers::Entity>().unwrap();
/// assert_eq!(meta.virtual_fields[0].name, "full_name");
/// # }
/// ```
///
/// A virtual field of another Entity fails to compile:
///
/// ```compile_fail,E0271
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/doctest/entities.rs"));
/// # use cakedome::dome::VirtualField;
/// # use cakedome::policy::ColumnAccess;
/// # fn main() {
/// const FULL_NAME: VirtualField<customers::Entity, String> = VirtualField::new("full_name");
///
/// let access = ColumnAccess::<orders::Entity>::all().hide(FULL_NAME);
/// # }
/// ```
///
/// So does a value function that returns another type than `T`:
///
/// ```compile_fail,E0308
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/doctest/domes.rs"));
/// # fn main() {
/// const CAPTION: VirtualField<customers::Entity, String> = VirtualField::new("caption");
///
/// fn number<'a>(_ctx: &'a Context, _row: &'a customers::Model) -> VirtualFuture<'a, i32> {
///     Box::pin(async move { Ok(1) })
/// }
///
/// let mut registry = Registry::new();
/// registry
///     .add(CustomersDome)
///     .virtual_field(CAPTION, |f| f.value(number));
/// # }
/// ```
///
/// And ordering a query by a virtual field:
///
/// ```compile_fail,E0277
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/doctest/entities.rs"));
/// # use cakedome::dome::VirtualField;
/// # use sea_orm::{EntityTrait, QueryOrder};
/// # fn main() {
/// const CAPTION: VirtualField<customers::Entity, String> = VirtualField::new("caption");
///
/// let query = customers::Entity::find().order_by_asc(CAPTION);
/// # }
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

/// A value type of a virtual field: any type that SeaORM can store in a column (`ValueType`) and
/// serde can serialize, such as `String`, `i64`, `Decimal`, `DateTime<Utc>`, `serde_json::Value` or
/// an enum with `DeriveActiveEnum` and `Serialize`, or an `Option` of one of them (nullable in the
/// schema).
///
/// Implemented for every such type. The `Serialize` decides the JSON, as for a column of the same
/// type.
pub trait VirtualType: Serialize + ValueType + Send + Sync + 'static {}

impl<T: Serialize + ValueType + Send + Sync + 'static> VirtualType for T {}

/// Settings of one virtual field, received by the closure of `DomeConfig::virtual_field`.
pub struct VirtualFieldConfig<E: EntityTrait, T> {
    value: Option<VirtualFn<E, T>>,
}

impl<E: EntityTrait, T> VirtualFieldConfig<E, T> {
    pub(super) fn new() -> Self {
        Self { value: None }
    }
}

impl<E: EntityTrait, T: VirtualType> VirtualFieldConfig<E, T> {
    /// Sets the function that computes the value of a row. Required.
    pub fn value(mut self, value: VirtualFn<E, T>) -> Self {
        self.value = Some(value);
        self
    }
}

impl<E: DomeEntity, T: VirtualType> VirtualFieldConfig<E, T> {
    /// Checks the settings and builds the meta and the value with its type erased.
    pub(super) fn build(
        self,
        dome: &str,
        name: &'static str,
    ) -> (VirtualFieldMeta, TypedVirtual<E>) {
        let Some(value) = self.value else {
            panic!("{dome}: virtual field {name} has no value");
        };
        let meta = VirtualFieldMeta {
            name,
            column_type: T::column_type(),
            nullable: T::is_option(),
        };
        (meta, TypedVirtual::new(dome, name, value))
    }
}

pub(crate) use erased::TypedVirtual;

mod erased {
    use std::sync::Arc;

    use sea_orm::EntityTrait;
    use serde_json::Value as Json;

    use super::{VirtualFn, VirtualFuture, VirtualType};
    use crate::context::Context;
    use crate::dome::DomeEntity;
    use crate::repo::RepoError;

    /// A registered virtual field of `E` with its value type erased. The registry holds them in
    /// registration order.
    pub(crate) struct TypedVirtual<E: EntityTrait> {
        pub(crate) name: &'static str,
        value: Arc<dyn ErasedValue<E>>,
    }

    impl<E: DomeEntity> TypedVirtual<E> {
        pub(crate) fn new<T: VirtualType>(
            dome: &str,
            name: &'static str,
            value: VirtualFn<E, T>,
        ) -> Self {
            Self {
                name,
                value: Arc::new(Typed {
                    label: format!("{dome}: virtual field {name}"),
                    value,
                }),
            }
        }
    }

    impl<E: EntityTrait> TypedVirtual<E> {
        /// Computes the value of `row` as JSON.
        pub(crate) fn json<'a>(
            &'a self,
            ctx: &'a Context,
            row: &'a E::Model,
        ) -> VirtualFuture<'a, Json> {
            self.value.json(ctx, row)
        }
    }

    trait ErasedValue<E: EntityTrait>: Send + Sync {
        fn json<'a>(&'a self, ctx: &'a Context, row: &'a E::Model) -> VirtualFuture<'a, Json>;
    }

    struct Typed<E: EntityTrait, T> {
        /// The field in an error for the developer.
        label: String,
        value: VirtualFn<E, T>,
    }

    impl<E: DomeEntity, T: VirtualType> ErasedValue<E> for Typed<E, T> {
        fn json<'a>(&'a self, ctx: &'a Context, row: &'a E::Model) -> VirtualFuture<'a, Json> {
            Box::pin(async move {
                let value = (self.value)(ctx, row).await?;
                serde_json::to_value(value).map_err(|e| {
                    RepoError::usage(format!(
                        "{}: the value cannot be serialized: {e}",
                        self.label
                    ))
                })
            })
        }
    }
}
