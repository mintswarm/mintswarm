//! The database catalog lookups of the code floor rule at apply: whether the database holds an
//! object before the pending migrations run, asked of `pg_catalog` under the migration lock.
//!
//! The object comes with its names as Postgres stores them, cut by
//! [`Object::stored`](super::narrowing::Object::stored). A relation, a type and a function are
//! looked up by schema and name, a function in any overload; a schema and an extension by name
//! alone, since neither is schema-scoped by name. A column or a constraint is judged by the
//! relation or type holding it, as the code floor rule's holder rule does, and the objects a
//! statement reaches without naming them always count as existing.

use crate::limited::{LimitedClient, StatementError};

use super::narrowing::{Name, Object};

/// A relation of a schema, by name.
const RELATION: &str = "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_class c \
     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     WHERE n.nspname = $1 AND c.relname = $2)";

/// A type or a domain of a schema, by name.
const TYPE: &str = "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_type t \
     JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace \
     WHERE n.nspname = $1 AND t.typname = $2)";

/// A function, procedure or aggregate of a schema, by name, any overload.
const FUNCTION: &str = "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_proc p \
     JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
     WHERE n.nspname = $1 AND p.proname = $2)";

/// A schema, by name.
const SCHEMA: &str = "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname = $1)";

/// An extension, by name.
const EXTENSION: &str = "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_extension WHERE extname = $1)";

/// Whether the database holds `object`, an object already cut to its stored names. A column or
/// a constraint exists when the relation or the type holding it does, and
/// [`Object::Dependants`] always exists, with no query.
pub(super) async fn existed(
    client: &LimitedClient,
    object: &Object,
) -> Result<bool, StatementError> {
    match object {
        Object::Relation(name) => named(client, RELATION, name).await,
        Object::Type(name) => named(client, TYPE, name).await,
        Object::Function(name) => named(client, FUNCTION, name).await,
        Object::Schema(schema) => one(client, SCHEMA, schema).await,
        Object::Extension(extension) => one(client, EXTENSION, extension).await,
        Object::Column(holder, _) | Object::Constraint(holder, _) => {
            Ok(named(client, RELATION, holder).await? || named(client, TYPE, holder).await?)
        }
        Object::Dependants(_) => Ok(true),
    }
}

/// Asks `query` with a schema and a name.
async fn named(client: &LimitedClient, query: &str, name: &Name) -> Result<bool, StatementError> {
    let row = client
        .query_one(query, &[&name.schema.as_str(), &name.name.as_str()])
        .await?;
    Ok(row.try_get(0)?)
}

/// Asks `query` with a name alone.
async fn one(client: &LimitedClient, query: &str, name: &str) -> Result<bool, StatementError> {
    let row = client.query_one(query, &[&name]).await?;
    Ok(row.try_get(0)?)
}
