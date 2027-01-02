//! `PathFilter`, the conditions of `Find::filter_path`, and how they are read: first too many of them are
//! refused, next the names of all of them are looked up, then the condition of the query is built.

use std::sync::Arc;

use sea_orm::Condition;
use sea_orm::sea_query::{Expr, IntoCondition};

use super::RepoError;
use super::path::{Place, column_path, unknown, usable_path};
use crate::association::Association;
use crate::context::Context;
use crate::dome::Dome;
use crate::registry::DomeOps;

/// Conditions on columns and associations given by name, joined with "and" or "or", for
/// `Find::filter_path`.
///
/// For names that are only known while the program runs, such as those that a user chooses, and to join
/// with "or" whether rows of an association exist, which `Find::has` and `Find::doesnt_have` cannot.
///
/// ```text
/// use sea_orm::ExprTrait;
///
/// // The contracts whose party "a" is called Yamada, and those without a stage.
/// let filter = PathFilter::any()
///     .has(
///         "parties",
///         PathFilter::all()
///             .column("role", |role| role.eq("a"))
///             .column("client.name", |name| name.eq("Yamada")),
///     )
///     .doesnt_have("stages", PathFilter::all());
/// let rows = ctx.repo::<ContractsDome>()
///     .find()
///     .filter_path(filter)
///     .all()
///     .await?;
/// ```
///
/// # One row, or rows of their own
///
/// **The conditions in one `has` are about one target.** Of conditions side by side, `column` and `has`
/// alike, each can be met by another one: `column("parties.role", ..)` beside
/// `column("parties.client.name", ..)` also keeps a contract where Yamada is the party "b" and someone
/// else is "a".
///
/// A row without a target does not meet a condition on it, not even `is_null`. To keep such rows too, add
/// a `doesnt_have` to an `any`:
///
/// ```text
/// PathFilter::any()
///     .column("owner.email", |email| email.is_null())
///     .doesnt_have("owner", PathFilter::all())
/// ```
///
/// As in `Find::has_where`, only the targets that this user can read count, not those left out by their
/// `row_access`, soft delete or `before_find`, or by the `filter` or `finder` of the association. A row
/// whose targets are all left out meets `doesnt_have`.
///
/// # Names
///
/// They are written as in `Find::order_by_path`: the names of associations, joined with `.`, and, for
/// `column`, at the end that of the column in the JSON of a row. A hasMany and a many-to-many can be
/// among the associations here. Inside a `has` and a `doesnt_have`, the names start at the target. As
/// there, a column whose own name has a `.` in it cannot be given, and may lead to another column. The
/// name of an association never has one (see `DomeConfig::association`).
///
/// All of them are looked up, whatever the other conditions, after `can(View)` of the Dome of the
/// `Find` and before any row is read. The query fails with `UnknownPath`, which holds the path as it was
/// given, if
///
/// - a name is empty or does not exist, or is not of the kind that belongs there: an association or a
///   virtual field where a column does, or a column where an association does,
/// - an association is not usable (see `Dome::column_access`),
/// - the column is `DomeConfig::hidden`, or `Dome::column_access` hides it, or
/// - it leads more than 10 associations away from the rows of the `Find`, counted through each `has` and
///   `doesnt_have` around it.
///
/// `Find::filter` does not refuse a column that this user may not see. Here the user may have chosen the
/// name, and which rows are found would tell the values of the column. One that only
/// `#[serde(skip_serializing)]` leaves out of the JSON is not refused: make a column whose values must
/// not be known `hidden`.
///
/// **Keep a list of the names that a user may choose in the application.** Within the 10 associations,
/// nothing keeps a query from being slow.
///
/// **Limit how many conditions a user may add as well.** MySQL can be slow to plan a query with seven or
/// more conditions on associations side by side in an `all`. From there on, each further one can take ten
/// times as long, as with a many-to-many, so that a query with about ten may never end. Those on one
/// target belong in one `has`, which avoids it. `max_execution_time` of MySQL ends a query that takes too
/// long with a `Db` error.
///
/// On any database, a query takes at most 100 conditions: many more would overflow the stack and end the
/// process. Each `column`, `has`, `doesnt_have` and `nest` is one, and those inside a `has`, a
/// `doesnt_have` or a `nest` count as well, in all the `filter_path` of the query together. A `filter_path`
/// without a condition counts as one. With more, the query fails with `TooManyConditions`, after
/// `can(View)` and before the names are looked up. On SQLite, which limits the depth of an expression,
/// fewer can be a `Db` error when associations are nested several levels deep.
///
/// # Values
///
/// **Give a value in the type of the column.** The function of a `column` gets an expression, which does
/// not convert values, as a column of the Entity (`ColumnTrait`) does for some types. With a value of
/// another type, PostgreSQL returns a `Db` error, and MySQL can find other rows without one: the number 0
/// equals the text `"abc"`. PostgreSQL also refuses a value for an `ENUM` column of the database, unless
/// it is made with `as_enum` of `sea_orm::ActiveEnum`, called by its trait as `ExprTrait` has a method of
/// that name too:
///
/// ```text
/// PathFilter::all().column("state", |state| state.eq(ActiveEnum::as_enum(&State::Signed)))
/// ```
///
/// **To find the rows without a value, use `is_null`.** Unlike with a column of the Entity, nothing equals
/// `None` here, and nothing differs from it either.
#[derive(Clone)]
pub struct PathFilter {
    any: bool,
    /// Without those that went beyond `MAX_CONDITIONS`.
    conditions: Vec<Named>,
    /// How many conditions were added, those inside them included.
    count: usize,
}

/// The conditions of all the `filter_path` of a query together. The SQL of conditions side by side is
/// nested as that of a `nest` is, so either would overflow the stack and end the process.
const MAX_CONDITIONS: usize = 100;

/// One condition, its names as given.
#[derive(Clone)]
enum Named {
    Filter(PathFilter),
    Column {
        path: String,
        condition: Arc<dyn Fn(Expr) -> Expr + Send + Sync>,
    },
    Has {
        path: String,
        target: PathFilter,
    },
    DoesntHave {
        path: String,
        target: PathFilter,
    },
}

impl PathFilter {
    /// Conditions that must all be met. Without one, every row is kept.
    pub fn all() -> Self {
        Self {
            any: false,
            conditions: Vec::new(),
            count: 0,
        }
    }

    /// Conditions of which one must be met. Without one, no row is kept.
    pub fn any() -> Self {
        Self {
            any: true,
            conditions: Vec::new(),
            count: 0,
        }
    }

    fn with(mut self, condition: Named) -> Self {
        let inside = match &condition {
            Named::Column { .. } => 0,
            Named::Filter(filter)
            | Named::Has { target: filter, .. }
            | Named::DoesntHave { target: filter, .. } => filter.count,
        };
        // Saturating, as a filter that holds clones of itself doubles the count each time.
        self.count = self.count.saturating_add(inside).saturating_add(1);
        // The query will be refused. Kept, a deep `nest` would overflow the stack when it is dropped.
        if self.count <= MAX_CONDITIONS {
            self.conditions.push(condition);
        }
        self
    }

    /// Adds `filter` as one condition, for an "or" within an "and" and the other way round.
    pub fn nest(self, filter: PathFilter) -> Self {
        self.with(Named::Filter(filter))
    }

    /// Adds a condition on the column that `path` names. `f` gets the column as an expression and returns
    /// the condition; `sea_orm::ExprTrait` has the comparisons.
    ///
    /// With associations before the column, as in `"parties.client.name"`, the condition is that there is
    /// a target that meets it, which a `has` with the `column` inside says as well.
    pub fn column(self, path: &str, f: impl Fn(Expr) -> Expr + Send + Sync + 'static) -> Self {
        self.with(Named::Column {
            path: path.to_string(),
            condition: Arc::new(f),
        })
    }

    /// Adds the condition that there is a target, at the end of the associations that `path` names, that
    /// meets `filter`. Give `PathFilter::all()` for any target. Which rows of the associations before the
    /// last one lead to it does not matter.
    pub fn has(self, path: &str, filter: PathFilter) -> Self {
        self.with(Named::Has {
            path: path.to_string(),
            target: filter,
        })
    }

    /// Adds the condition that there is no target that meets `filter`: the opposite of `has`.
    ///
    /// As in `Find::doesnt_have`, a row is kept when its own column or the foreign key of a child row is
    /// NULL.
    pub fn doesnt_have(self, path: &str, filter: PathFilter) -> Self {
        self.with(Named::DoesntHave {
            path: path.to_string(),
            target: filter,
        })
    }

    /// Looks up all the names, from `D` on. `UnknownPath` if one does not lead to an association or a
    /// column that the viewer may know, so call it only after `can(View)`.
    pub(super) async fn look_up<D: Dome>(&self, ctx: &Context) -> Result<FoundFilter, RepoError> {
        self.look_up_from(ctx, Place::own::<D>(ctx)?).await
    }

    async fn look_up_from(&self, ctx: &Context, from: Place<'_>) -> Result<FoundFilter, RepoError> {
        let mut conditions = Vec::with_capacity(self.conditions.len());
        for condition in &self.conditions {
            conditions.push(match condition {
                Named::Filter(filter) => Box::pin(filter.look_up_from(ctx, from)).await?,
                Named::Column { path, condition } => {
                    let (associations, column) = column_path(ctx, from, path, |_| true).await?;
                    FoundFilter::Has {
                        associations,
                        target: Box::new(FoundFilter::Own(condition(column))),
                    }
                }
                Named::Has { path, target } => look_up_has(ctx, from, path, target).await?,
                Named::DoesntHave { path, target } => {
                    let has = look_up_has(ctx, from, path, target).await?;
                    let dome = ctx.registry().ops(&from.meta.name);
                    FoundFilter::DoesntHave {
                        dome: Arc::clone(dome.ok_or_else(|| unknown(path))?),
                        has: Box::new(has),
                    }
                }
            });
        }
        Ok(FoundFilter::Joined {
            any: self.any,
            conditions,
        })
    }
}

/// `TooManyConditions` if `filters`, all those of a query, have more than `MAX_CONDITIONS` together.
pub(super) fn check_count(filters: &[PathFilter]) -> Result<(), RepoError> {
    // One without a condition is in the SQL as well, as a condition that no row meets if it is an `any`.
    let counts = filters.iter().map(|filter| filter.count.max(1));
    if counts.fold(0, usize::saturating_add) > MAX_CONDITIONS {
        return Err(RepoError::TooManyConditions);
    }
    Ok(())
}

async fn look_up_has(
    ctx: &Context,
    from: Place<'_>,
    path: &str,
    target: &PathFilter,
) -> Result<FoundFilter, RepoError> {
    let (associations, end) = usable_path(ctx, from, path).await?;
    let target = Box::pin(target.look_up_from(ctx, end)).await?;
    Ok(FoundFilter::Has {
        associations,
        target: Box::new(target),
    })
}

/// A `PathFilter` or a condition of one, its names looked up.
pub(super) enum FoundFilter {
    /// A condition on the columns of the table itself.
    Own(Expr),
    Joined {
        any: bool,
        conditions: Vec<FoundFilter>,
    },
    /// There is a target that meets `target`, at the end of the associations, each from the target of
    /// the one before; the row itself without any.
    Has {
        associations: Vec<Arc<dyn Association>>,
        target: Box<FoundFilter>,
    },
    DoesntHave {
        /// That of the table that `has` is a condition on.
        dome: Arc<dyn DomeOps>,
        has: Box<FoundFilter>,
    },
}

impl FoundFilter {
    /// Builds the condition for a query on the table. Runs the `row_access` and `before_find` of the
    /// targets, so call it only to read rows.
    pub(super) async fn condition(&self, ctx: &Context) -> Result<Condition, RepoError> {
        match self {
            FoundFilter::Own(condition) => Ok(condition.clone().into_condition()),
            FoundFilter::Joined { any, conditions } => {
                let mut joined = if *any {
                    Condition::any()
                } else {
                    Condition::all()
                };
                for condition in conditions {
                    joined = joined.add(Box::pin(condition.condition(ctx)).await?);
                }
                Ok(joined)
            }
            FoundFilter::Has {
                associations,
                target,
            } => {
                let mut matching = Box::pin(target.condition(ctx)).await?;
                for association in associations.iter().rev() {
                    matching = association.matching_condition(ctx, matching).await?;
                }
                Ok(matching)
            }
            FoundFilter::DoesntHave { dome, has } => {
                let matching = Box::pin(has.condition(ctx)).await?;
                Ok(dome.not_matching(matching))
            }
        }
    }
}
