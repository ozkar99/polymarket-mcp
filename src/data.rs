//! Client for Polymarket's public Data API (https://data-api.polymarket.com).
//!
//! The Data API serves user- and market-level analytics: positions, trade
//! history, activity, holders, portfolio value, leaderboards, open interest
//! and live volume. All read-only, no auth.
//!
//! NB: we issue these requests directly rather than through
//! `polymarket_client_sdk_v2`'s `data` client because that crate's Data
//! response types derive only `Deserialize`, so they can't be re-serialized
//! to the JSON an MCP client needs. Hitting the REST endpoints directly also
//! passes every field through to the model without loss. Endpoint paths and
//! query-param names mirror the SDK exactly.
//!
//! Wallets are 0x-prefixed Ethereum addresses; markets are referenced by their
//! 0x `conditionId` (available from the gamma `get_market` tool).

use anyhow::{Context, Result};
use serde_json::Value;
use std::time::Duration;

#[derive(Clone)]
pub struct DataClient {
    http: reqwest::Client,
    base: String,
}

type Query<'a> = Vec<(&'a str, String)>;

impl DataClient {
    pub fn new(base: String) -> Self {
        let http = reqwest::Client::builder()
            .user_agent("polymarket-mcp/0.1")
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .expect("failed to build reqwest client");
        Self { http, base }
    }

    async fn get(&self, path: &str, query: &Query<'_>) -> Result<Value> {
        let url = format!("{}/{}", self.base, path);
        let resp = self
            .http
            .get(&url)
            .query(query)
            .send()
            .await
            .with_context(|| format!("request to {url} failed"))?;
        let status = resp.status();
        let body = resp.text().await.context("reading response body")?;
        if !status.is_success() {
            anyhow::bail!("Data API returned {status}: {}", truncate(&body, 300));
        }
        serde_json::from_str(&body).with_context(|| format!("parsing JSON from {url}"))
    }

    pub async fn positions(
        &self,
        user: &str,
        limit: Option<i32>,
        offset: Option<i32>,
    ) -> Result<Value> {
        let mut q = vec![("user", user.trim().to_string())];
        push_paging(&mut q, limit, offset);
        self.get("positions", &q).await
    }

    pub async fn closed_positions(
        &self,
        user: &str,
        limit: Option<i32>,
        offset: Option<i32>,
    ) -> Result<Value> {
        let mut q = vec![("user", user.trim().to_string())];
        push_paging(&mut q, limit, offset);
        self.get("closed-positions", &q).await
    }

    pub async fn trades(
        &self,
        user: Option<&str>,
        limit: Option<i32>,
        offset: Option<i32>,
    ) -> Result<Value> {
        let mut q = Query::new();
        if let Some(u) = user {
            q.push(("user", u.trim().to_string()));
        }
        push_paging(&mut q, limit, offset);
        self.get("trades", &q).await
    }

    pub async fn activity(
        &self,
        user: &str,
        limit: Option<i32>,
        offset: Option<i32>,
    ) -> Result<Value> {
        let mut q = vec![("user", user.trim().to_string())];
        push_paging(&mut q, limit, offset);
        self.get("activity", &q).await
    }

    pub async fn holders(&self, markets: Vec<String>, limit: Option<i32>) -> Result<Value> {
        let mut q = vec![("market", join_markets(&markets))];
        if let Some(l) = limit {
            q.push(("limit", l.to_string()));
        }
        self.get("holders", &q).await
    }

    pub async fn portfolio_value(
        &self,
        user: &str,
        markets: Option<Vec<String>>,
    ) -> Result<Value> {
        let mut q = vec![("user", user.trim().to_string())];
        if let Some(m) = markets.filter(|m| !m.is_empty()) {
            q.push(("market", join_markets(&m)));
        }
        self.get("value", &q).await
    }

    pub async fn leaderboard(&self, limit: Option<i32>, offset: Option<i32>) -> Result<Value> {
        let mut q = Query::new();
        push_paging(&mut q, limit, offset);
        self.get("v1/leaderboard", &q).await
    }

    pub async fn open_interest(&self, markets: Option<Vec<String>>) -> Result<Value> {
        let mut q = Query::new();
        if let Some(m) = markets.filter(|m| !m.is_empty()) {
            q.push(("market", join_markets(&m)));
        }
        self.get("oi", &q).await
    }

    pub async fn live_volume(&self, id: u64) -> Result<Value> {
        self.get("live-volume", &vec![("id", id.to_string())]).await
    }
}

fn push_paging(q: &mut Query<'_>, limit: Option<i32>, offset: Option<i32>) {
    if let Some(l) = limit {
        q.push(("limit", l.to_string()));
    }
    if let Some(o) = offset {
        q.push(("offset", o.to_string()));
    }
}

fn join_markets(markets: &[String]) -> String {
    markets
        .iter()
        .map(|m| m.trim())
        .collect::<Vec<_>>()
        .join(",")
}

/// Cap an error body so a multi-KB HTML error page doesn't get forwarded to
/// the model wholesale. Truncates on a UTF-8 boundary and notes the full size.
fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… ({} bytes total)", &s[..end], s.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_markets_trims_and_joins() {
        assert_eq!(
            join_markets(&[" 0xabc ".to_string(), "0xdef".to_string()]),
            "0xabc,0xdef"
        );
    }

    #[test]
    fn push_paging_adds_only_present_values() {
        let mut q = Query::new();
        push_paging(&mut q, Some(10), Some(5));
        assert_eq!(
            q,
            vec![("limit", "10".to_string()), ("offset", "5".to_string())]
        );

        let mut empty = Query::new();
        push_paging(&mut empty, None, None);
        assert!(empty.is_empty());
    }

    #[test]
    fn truncate_leaves_short_strings_untouched() {
        assert_eq!(truncate("hello", 300), "hello");
    }

    #[test]
    fn truncate_caps_long_strings() {
        let out = truncate(&"a".repeat(1000), 300);
        assert!(out.starts_with(&"a".repeat(300)));
        assert!(out.contains("1000 bytes total"));
    }
}
