#![allow(clippy::disallowed_methods)]

use diesel::{
    QueryResult,
    backend::Backend,
    connection::SimpleConnection,
    expression::{SqlLiteral, TypedExpressionType},
    query_builder::{BoxedSqlQuery, SqlQuery},
};

pub fn sql_query(query: &'static str) -> SqlQuery {
    diesel::sql_query(query)
}

pub fn sql<ST: TypedExpressionType>(sql: &'static str) -> SqlLiteral<ST> {
    diesel::dsl::sql(sql)
}

pub trait BatchExecute {
    fn batch_execute(&mut self, query: &'static str) -> QueryResult<()>;
}

impl<C: SimpleConnection> BatchExecute for C {
    fn batch_execute(&mut self, query: &'static str) -> QueryResult<()> {
        SimpleConnection::batch_execute(self, query)
    }
}

pub trait PushSql {
    #[must_use]
    fn push_sql(self, sql: &'static str) -> Self;
}

impl<DB: Backend, Query> PushSql for BoxedSqlQuery<'_, DB, Query> {
    fn push_sql(self, sql: &'static str) -> Self {
        self.sql(sql)
    }
}
