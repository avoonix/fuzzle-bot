#![expect(clippy::disallowed_methods)]

use diesel::{
    QueryResult,
    connection::SimpleConnection,
    expression::{SqlLiteral, TypedExpressionType},
    query_builder::SqlQuery,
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
