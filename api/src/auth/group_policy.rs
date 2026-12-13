//! Optional group policies consume only locally configured group IDs. They never
//! convert an external group name into an application role. The same verified
//! claims can also decide who may sign in at all (required groups).
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct GroupPolicy {
    defaults: Vec<Uuid>,
    claim: String,
    mapping: BTreeMap<String, Vec<Uuid>>,
    enabled: bool,
    required: Option<Required>,
}

/// Single sign-on is only for people whose verified ID token carries one of
/// `values` under `claim`.
struct Required {
    claim: String,
    values: BTreeSet<String>,
}

/// What the required-groups rule says about one verified ID token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Gate {
    /// No rule is set, so everyone the provider signs in passes.
    Open,
    /// The token carries one of the required values.
    Allowed,
    /// The claim is there and holds none of the required values.
    NotListed,
    /// The provider sent no such claim. Some providers leave it out for a person
    /// who is in no group at all, so this refuses like `NotListed`.
    Missing,
    /// The claim is neither a string nor a list of strings.
    Unreadable,
}

impl Gate {
    /// Why the rule refuses, as the Activity page stores it; None when it lets
    /// the person in.
    pub(super) fn refusal(self) -> Option<&'static str> {
        match self {
            Gate::Open | Gate::Allowed => None,
            Gate::NotListed => Some("not_allowed"),
            Gate::Missing => Some("claim_missing"),
            Gate::Unreadable => Some("claim_unreadable"),
        }
    }
}

/// What a verified ID token holds under one claim name.
enum Claim<'a> {
    Missing,
    Values(Vec<&'a str>),
    Unreadable,
}

/// A claim's values: a list of strings, or one string taken as a single value.
/// Nothing is split, so a provider that joins values into one string matches only
/// as that whole string.
fn read<'a>(claims: &'a serde_json::Value, name: &str) -> Claim<'a> {
    use serde_json::Value;
    match claims.get(name) {
        None | Some(Value::Null) => Claim::Missing,
        Some(Value::String(one)) => Claim::Values(vec![one]),
        Some(Value::Array(items)) => items
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<_>>>()
            .map_or(Claim::Unreadable, Claim::Values),
        Some(_) => Claim::Unreadable,
    }
}

fn valid_claim_name(claim: &str) -> bool {
    !claim.is_empty() && claim.len() <= 128 && !claim.chars().any(char::is_control)
}
impl GroupPolicy {
    pub(super) fn from_env(oidc: bool) -> anyhow::Result<Self> {
        Self::parse(
            text("OBLETH_CHAT_DEFAULT_GROUP_IDS").as_deref(),
            text("OBLETH_CHAT_OIDC_GROUP_CLAIM").as_deref(),
            text("OBLETH_CHAT_OIDC_GROUP_MAP").as_deref(),
            oidc,
        )?
        .requiring(
            text("OBLETH_CHAT_OIDC_REQUIRED_CLAIM").as_deref(),
            text("OBLETH_CHAT_OIDC_REQUIRED_GROUPS").as_deref(),
            oidc,
        )
    }
    /// Adds the required-groups rule: `values` is a JSON list of claim values, one
    /// of which a sign-in must carry under `claim` (the group claim when not named).
    pub(super) fn requiring(
        mut self,
        claim: Option<&str>,
        values: Option<&str>,
        oidc: bool,
    ) -> anyhow::Result<Self> {
        let Some(values) = values else {
            if claim.is_some() {
                bail!("OBLETH_CHAT_OIDC_REQUIRED_CLAIM needs OBLETH_CHAT_OIDC_REQUIRED_GROUPS");
            }
            return Ok(self);
        };
        if !oidc {
            bail!("OBLETH_CHAT_OIDC_REQUIRED_GROUPS requires OIDC configuration");
        }
        let values: BTreeSet<String> = serde_json::from_str::<Vec<String>>(values)
            .context(
                "OBLETH_CHAT_OIDC_REQUIRED_GROUPS must be a JSON list of claim values, such as [\"chat-users\"]",
            )?
            .into_iter()
            .collect();
        // An empty list would refuse everyone; leave the setting out to turn it off.
        if values.is_empty()
            || values.len() > 100
            || values
                .iter()
                .any(|v| v.is_empty() || v.len() > 256 || v.chars().any(char::is_control))
        {
            bail!("OBLETH_CHAT_OIDC_REQUIRED_GROUPS must list 1–100 values of 1–256 printable characters");
        }
        let claim = claim.map_or_else(|| self.claim.clone(), str::to_owned);
        if !valid_claim_name(&claim) {
            bail!("OIDC required claim must be 1–128 printable characters");
        }
        self.required = Some(Required { claim, values });
        Ok(self)
    }
    /// The claim the required-groups rule reads, when the rule is set.
    pub(super) fn required_claim(&self) -> Option<&str> {
        self.required.as_ref().map(|r| r.claim.as_str())
    }
    pub(super) fn parse(
        defaults: Option<&str>,
        claim: Option<&str>,
        mapping: Option<&str>,
        oidc: bool,
    ) -> anyhow::Result<Self> {
        if !oidc && (claim.is_some() || mapping.is_some()) {
            bail!("OIDC group mapping requires OIDC configuration");
        }
        let defaults = defaults
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Uuid::parse_str)
            .collect::<Result<BTreeSet<_>, _>>()
            .context("Default groups must be comma-separated UUIDs")?
            .into_iter()
            .collect::<Vec<_>>();
        let claim = claim.unwrap_or("groups").to_owned();
        if !valid_claim_name(&claim) {
            bail!("OIDC group claim must be 1–128 printable characters");
        }
        let parsed: BTreeMap<String, Vec<Uuid>> = serde_json::from_str(mapping.unwrap_or("{}"))
            .context("OIDC group map must map claim values to arrays of group UUIDs")?;
        if defaults.len() > 100
            || parsed.len() > 100
            || parsed.iter().any(|(k, v)| {
                k.is_empty() || k.len() > 256 || k.chars().any(char::is_control) || v.len() > 100
            })
        {
            bail!("Group policy exceeds its 100-group/rule limit");
        }
        Ok(Self {
            defaults,
            claim,
            mapping: parsed,
            enabled: mapping.is_some(),
            required: None,
        })
    }
    pub(super) async fn validate(&self, pool: &PgPool) -> anyhow::Result<()> {
        let ids = self
            .defaults
            .iter()
            .chain(self.mapping.values().flatten())
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return Ok(());
        }
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM user_groups WHERE id=ANY($1)")
            .bind(&ids)
            .fetch_one(pool)
            .await?;
        if count != ids.len() as i64 {
            bail!("Configured group policy references a group that does not exist");
        }
        Ok(())
    }
    pub(super) async fn initial(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        user_id: Uuid,
    ) -> Result<(), ApiError> {
        for group_id in &self.defaults {
            sqlx::query("INSERT INTO user_group_members(group_id,user_id) SELECT id,$2 FROM user_groups WHERE id=$1 ON CONFLICT DO NOTHING").bind(group_id).bind(user_id).execute(&mut **tx).await?;
        }
        Ok(())
    }
    /// The claims of an ID token, or None when no rule here reads them. The caller
    /// must first verify this exact token's signature, issuer, audience, expiry,
    /// nonce, azp and at_hash with openidconnect. CoreClient discards extension
    /// claims; reading its verified original payload here retains a configurable
    /// claim name without trusting an unverified JWT.
    pub(super) fn claims_of_verified_token(
        &self,
        token: &str,
    ) -> Result<Option<serde_json::Value>, ApiError> {
        if !self.enabled && self.required.is_none() {
            return Ok(None);
        }
        let payload = token
            .split('.')
            .nth(1)
            .filter(|s| s.len() <= 65536)
            .ok_or_else(ApiError::unauthorized)?;
        let raw = URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|_| ApiError::unauthorized())?;
        serde_json::from_slice(&raw)
            .map(Some)
            .map_err(|_| ApiError::unauthorized())
    }
    /// Whether the required-groups rule lets this sign-in through. `claims` is what
    /// `claims_of_verified_token` returned.
    pub(super) fn gate(&self, claims: Option<&serde_json::Value>) -> Gate {
        let (Some(required), Some(claims)) = (&self.required, claims) else {
            return Gate::Open;
        };
        match read(claims, &required.claim) {
            Claim::Missing => Gate::Missing,
            Claim::Unreadable => Gate::Unreadable,
            Claim::Values(values) => {
                if values.iter().any(|value| required.values.contains(*value)) {
                    Gate::Allowed
                } else {
                    Gate::NotListed
                }
            }
        }
    }
    /// The Chat groups the provider's groups map to. `claims` is what
    /// `claims_of_verified_token` returned.
    pub(super) fn mapped_groups(
        &self,
        claims: Option<&serde_json::Value>,
    ) -> Result<Vec<Uuid>, ApiError> {
        let Some(claims) = claims.filter(|_| self.enabled) else {
            return Ok(vec![]);
        };
        let external = match read(claims, &self.claim) {
            Claim::Missing => vec![],
            Claim::Values(values) => values,
            Claim::Unreadable => {
                return Err(ApiError::new(
                    StatusCode::UNAUTHORIZED,
                    "OIDC groups claim must be a group name or a list of group names",
                ))
            }
        };
        Ok(external
            .into_iter()
            .filter_map(|name| self.mapping.get(name))
            .flatten()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect())
    }
    pub(super) async fn reconcile(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        user_id: Uuid,
        groups: &[Uuid],
    ) -> Result<(), ApiError> {
        if !self.enabled {
            return Ok(());
        }
        // Manual membership always wins. Only rows originally inserted by this
        // policy are removed when the provider no longer grants their group.
        let removed=sqlx::query("DELETE FROM user_group_members WHERE user_id=$1 AND managed_oidc AND NOT(group_id=ANY($2))").bind(user_id).bind(groups).execute(&mut **tx).await?.rows_affected();
        let mut added = 0;
        for group_id in groups {
            added+=sqlx::query("INSERT INTO user_group_members(group_id,user_id,managed_oidc) SELECT id,$2,TRUE FROM user_groups WHERE id=$1 ON CONFLICT DO NOTHING").bind(group_id).bind(user_id).execute(&mut **tx).await?.rows_affected();
        }
        if added + removed > 0 {
            audit::record(
                &mut **tx,
                Some(user_id),
                Action::OIDC_GROUPS_RECONCILED,
                Target::user(user_id),
                json!({"added":added,"removed":removed}),
            )
            .await?;
        }
        Ok(())
    }
}
