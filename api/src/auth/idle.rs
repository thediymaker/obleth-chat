//! Sign-ins nobody uses any more end by themselves after a number of days an
//! administrator sets. The hourly cleanup ends them (`retention::run_once`).
use super::*;
use serde_json::Value;

/// Sign-ins one cleanup ends at most; the rest go with the next ones.
const BATCH: i64 = 500;

pub(super) fn router() -> Router<Auth> {
    Router::new().route("/api/admin/sign-ins", get(read).put(save))
}

/// Days without use after which a sign-in ends; none when only its expiry ends it.
pub(super) async fn days(pool: &PgPool) -> Result<Option<i32>, sqlx::Error> {
    sqlx::query_scalar("SELECT idle_days FROM sign_in_settings WHERE id")
        .fetch_one(pool)
        .await
}

fn answer(auth: &Auth, idle_days: Option<i32>) -> Json<Value> {
    Json(json!({"idleDays": idle_days, "sessionHours": auth.config.session_hours}))
}

/// Ends the sign-ins not used for the days set, and says how many. An API token made in a
/// sign-in uses it, and so does work Chat does for the person with its provider grant,
/// such as a routine: that is not written down, so a grant whose access token was good
/// within those days counts as used. One with no last use was not used since Chat began
/// to note it, so its days count from then.
///
/// A sign-in with a provider grant also stays while an API token made in it can be used:
/// the token is checked at the provider through that grant, so without it someone removed
/// there could go on reading with the token until it expires.
pub(crate) async fn end_unused(tx: &mut Transaction<'_, Postgres>) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "WITH unused AS (SELECT NOW() - make_interval(days => idle_days) AS since FROM sign_in_settings \
         WHERE id AND idle_days IS NOT NULL) \
         DELETE FROM auth_sessions WHERE id IN (SELECT s.id FROM auth_sessions s, unused \
         WHERE COALESCE(s.last_used_at, GREATEST(s.created_at, \
         (SELECT installed_on FROM _sqlx_migrations WHERE version = 138))) < unused.since \
         AND NOT EXISTS (SELECT 1 FROM api_tokens t WHERE t.session_id = s.id AND t.last_used_at >= unused.since) \
         AND NOT EXISTS (SELECT 1 FROM oidc_grants g WHERE g.session_id = s.id \
         AND (GREATEST(g.refreshed_at, g.access_expires_at) >= unused.since \
         OR EXISTS (SELECT 1 FROM api_tokens t WHERE t.session_id = s.id AND t.revoked_at IS NULL AND t.expires_at > NOW()))) \
         ORDER BY s.id LIMIT $1 FOR UPDATE OF s SKIP LOCKED)",
    )
    .bind(BATCH)
    .execute(&mut **tx)
    .await?
    .rows_affected())
}

async fn read(State(auth): State<Auth>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    auth.require_admin(&headers, false).await?;
    Ok(answer(&auth, days(&auth.pool).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    // A body without it is refused, so leaving it out never means "never".
    #[serde(deserialize_with = "Option::deserialize")]
    idle_days: Option<i32>,
}

async fn save(
    State(auth): State<Auth>,
    headers: HeaderMap,
    Json(input): Json<Input>,
) -> Result<Json<Value>, ApiError> {
    let admin = auth.require_admin(&headers, true).await?;
    if input.idle_days.is_some_and(|n| !(1..=365).contains(&n)) {
        return Err(ApiError::bad("Unused sign-ins end after 1 to 365 days"));
    }
    let mut tx = crate::operations::admin_transaction(&auth.pool, admin.id).await?;
    sqlx::query("UPDATE sign_in_settings SET idle_days = $1, updated_at = NOW() WHERE id")
        .bind(input.idle_days)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut *tx,
        Some(admin.id),
        Action::SIGN_INS_UPDATE,
        Target::site(),
        json!({"idleDays": input.idle_days}),
    )
    .await?;
    tx.commit().await?;
    Ok(answer(&auth, input.idle_days))
}
