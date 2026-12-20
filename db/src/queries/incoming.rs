use chrono::NaiveDateTime;
use diesel::prelude::*;
use telegram::UserId;

use super::{
    super::{
        DatabaseError,
        schema::{bot_state, incoming_update},
    },
    Database,
};

pub struct NewUpdate {
    pub update_id: i64,
    pub sender: UserId,
    pub replace_key: String,
    pub kind: i64,
    pub body: String,
}

#[derive(Debug, Queryable, Selectable)]
#[diesel(table_name = incoming_update)]
pub struct StoredUpdate {
    pub id: i64,
    pub update_id: i64,
    pub sender: UserId,
    pub kind: i64,
    pub stored_at: NaiveDateTime,
    pub body: String,
}

impl Database {
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn update_offset(&self) -> Result<i64, DatabaseError> {
        self.exec(|conn| Ok(bot_state::table.select(bot_state::update_offset).first(conn)?))
            .await
    }

    #[tracing::instrument(skip(self, updates), err(Debug))]
    pub async fn store_updates(
        &self,
        updates: Vec<NewUpdate>,
        offset: i64,
        now: NaiveDateTime,
    ) -> Result<Vec<StoredUpdate>, DatabaseError> {
        self.exec_write(move |conn| {
            conn.immediate_transaction(|conn| {
                let mut replaced = vec![];
                for update in updates {
                    let sender = incoming_update::sender.eq(update.sender);
                    if !update.replace_key.is_empty() {
                        replaced.extend(
                            diesel::delete(
                                incoming_update::table
                                    .filter(sender.and(incoming_update::replace_key.eq(&update.replace_key))),
                            )
                            .returning(StoredUpdate::as_returning())
                            .get_results(conn)?,
                        );
                    }
                    let turn: i64 = incoming_update::table.filter(sender).count().get_result(conn)?;
                    diesel::insert_into(incoming_update::table)
                        .values((
                            incoming_update::update_id.eq(update.update_id),
                            sender,
                            incoming_update::replace_key.eq(update.replace_key),
                            incoming_update::kind.eq(update.kind),
                            incoming_update::turn.eq(turn),
                            incoming_update::stored_at.eq(now),
                            incoming_update::body.eq(update.body),
                        ))
                        .execute(conn)?;
                }
                diesel::update(bot_state::table)
                    .set(bot_state::update_offset.eq(offset))
                    .execute(conn)?;
                Ok(replaced)
            })
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn pick_update(&self, running: Vec<UserId>) -> Result<Option<StoredUpdate>, DatabaseError> {
        let senders = running.clone();
        if self
            .exec(move |conn| Ok::<_, DatabaseError>(next_update(conn, &senders)?.is_none()))
            .await?
        {
            return Ok(None);
        }
        self.exec_write(move |conn| {
            conn.immediate_transaction(|conn| {
                let update = next_update(conn, &running)?;
                if let Some(update) = &update {
                    diesel::delete(incoming_update::table.find(update.id)).execute(conn)?;
                }
                Ok(update)
            })
        })
        .await
    }

    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn count_waiting_updates(&self) -> Result<(i64, Option<NaiveDateTime>), DatabaseError> {
        self.exec(|conn| {
            Ok(incoming_update::table
                .select((diesel::dsl::count_star(), diesel::dsl::min(incoming_update::stored_at)))
                .first(conn)?)
        })
        .await
    }
}

fn next_update(conn: &mut SqliteConnection, running: &[UserId]) -> QueryResult<Option<StoredUpdate>> {
    let earlier = diesel::alias!(incoming_update as earlier);
    incoming_update::table
        .filter(incoming_update::sender.ne_all(running))
        .filter(diesel::dsl::not(diesel::dsl::exists(
            earlier.filter(
                earlier
                    .field(incoming_update::sender)
                    .eq(incoming_update::sender)
                    .and(earlier.field(incoming_update::id).lt(incoming_update::id)),
            ),
        )))
        .order_by((incoming_update::turn, incoming_update::id))
        .select(StoredUpdate::as_select())
        .first(conn)
        .optional()
}
