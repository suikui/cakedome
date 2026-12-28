//! Every operation in every state that can change its outcome, in one table. The outcomes are
//! written without a wildcard, so that a new operation or state does not compile until all of its
//! cells are filled in.
//!
//! Each cell has its own rows. A refused operation must leave them as they were, and leaves a
//! transaction usable only if it writes nothing or was refused before its write began.
//!
//! The same table is checked for primary keys of one column and of two.
//!
//! The states of that table are there when an operation begins. What a hook or the database changes
//! while it runs has tables of its own: `moved_rows`, `computed_keys` and `hooks`.

mod computed_keys;
mod hooks;
mod moved_rows;
mod one_column;
mod two_columns;

use cakedome::repo::RepoError;

/// The error in a few words: the fields or the inputs with their codes, or its kind.
fn error(error: RepoError) -> String {
    match error {
        RepoError::Forbidden => "forbidden".to_string(),
        RepoError::NotFound => "not found".to_string(),
        RepoError::Usage(_) => "usage".to_string(),
        RepoError::Conflict => "conflict".to_string(),
        RepoError::Db(_) => "db".to_string(),
        RepoError::App(_) => "app".to_string(),
        RepoError::Validation(errors) => errors
            .0
            .iter()
            .flat_map(|(field, list)| list.iter().map(move |e| format!("{field}: {}", e.code)))
            .collect::<Vec<_>>()
            .join(", "),
        RepoError::IndexedValidation {
            association,
            errors,
        } => errors
            .iter()
            .map(|e| {
                let field = e.field.as_deref().map(|field| format!(" {field}"));
                let field = field.unwrap_or_default();
                format!("{association} {}{field}: {}", e.index, e.error.code)
            })
            .collect::<Vec<_>>()
            .join(", "),
        other => format!("{other:?}"),
    }
}
