//! Wrapper over the official Polymarket SDK's Gamma client
//! (`polymarket_client_sdk_v2`, `gamma` feature).
//!
//! Everything here is the public, read-only Gamma API — no key or wallet.
//! Typed SDK responses are re-serialized to JSON for MCP clients, and the
//! large list responses (markets/events) are trimmed to the fields a model
//! actually needs.

use anyhow::{Context, Result};
use polymarket_client_sdk_v2::gamma::Client;
use polymarket_client_sdk_v2::gamma::types::request::{
    EventByIdRequest, EventBySlugRequest, EventsRequest, MarketByIdRequest, MarketBySlugRequest,
    MarketsRequest, RelatedTagsByIdRequest, SearchRequest, SeriesByIdRequest, SeriesListRequest,
    TagByIdRequest, TagBySlugRequest, TagsRequest, TeamsRequest,
};
use serde::Serialize;
use serde_json::Value;

/// Common list filters our MCP tools accept.
#[derive(Debug, Default)]
pub struct ListFilters {
    pub limit: Option<i32>,
    pub offset: Option<i32>,
    pub order: Option<String>,
    pub ascending: Option<bool>,
    pub closed: Option<bool>,
    pub active: Option<bool>,
    pub tag_id: Option<String>,
}

#[derive(Clone)]
pub struct PolymarketClient {
    gamma: Client,
}

impl PolymarketClient {
    pub fn new(gamma_url: &str) -> anyhow::Result<Self> {
        Ok(Self {
            gamma: Client::new(gamma_url).map_err(api_err)?,
        })
    }

    // --- Markets ---------------------------------------------------------

    pub async fn list_markets(&self, f: &ListFilters) -> Result<Value> {
        let req = MarketsRequest::builder()
            .maybe_limit(f.limit)
            .maybe_offset(f.offset)
            .maybe_order(f.order.clone())
            .maybe_ascending(f.ascending)
            .maybe_closed(f.closed)
            .maybe_tag_id(f.tag_id.clone())
            .build();
        let markets = self.gamma.markets(&req).await.map_err(api_err)?;
        Ok(trim(to_value(&markets)?, summarize_market))
    }

    pub async fn get_market_by_id(&self, id: String) -> Result<Value> {
        let req = MarketByIdRequest::builder().id(id).build();
        let mut v = to_value(&self.gamma.market_by_id(&req).await.map_err(api_err)?)?;
        decode_market(&mut v);
        Ok(v)
    }

    pub async fn get_market_by_slug(&self, slug: String) -> Result<Value> {
        let req = MarketBySlugRequest::builder().slug(slug).build();
        let mut v = to_value(&self.gamma.market_by_slug(&req).await.map_err(api_err)?)?;
        decode_market(&mut v);
        Ok(v)
    }

    // --- Events ----------------------------------------------------------

    pub async fn list_events(&self, f: &ListFilters) -> Result<Value> {
        let req = EventsRequest::builder()
            .maybe_limit(f.limit)
            .maybe_offset(f.offset)
            // EventsRequest.order is a Vec; wrap a single sort field.
            .maybe_order(f.order.clone().map(|o| vec![o]))
            .maybe_ascending(f.ascending)
            .maybe_closed(f.closed)
            .maybe_active(f.active)
            .maybe_tag_id(f.tag_id.clone())
            .build();
        let events = self.gamma.events(&req).await.map_err(api_err)?;
        Ok(trim(to_value(&events)?, summarize_event))
    }

    pub async fn get_event_by_id(&self, id: String) -> Result<Value> {
        let req = EventByIdRequest::builder().id(id).build();
        let mut v = to_value(&self.gamma.event_by_id(&req).await.map_err(api_err)?)?;
        decode_event_markets(&mut v);
        Ok(v)
    }

    pub async fn get_event_by_slug(&self, slug: String) -> Result<Value> {
        let req = EventBySlugRequest::builder().slug(slug).build();
        let mut v = to_value(&self.gamma.event_by_slug(&req).await.map_err(api_err)?)?;
        decode_event_markets(&mut v);
        Ok(v)
    }

    // --- Tags ------------------------------------------------------------

    pub async fn list_tags(&self, limit: Option<i32>, offset: Option<i32>) -> Result<Value> {
        let req = TagsRequest::builder()
            .maybe_limit(limit)
            .maybe_offset(offset)
            .build();
        to_value(&self.gamma.tags(&req).await.map_err(api_err)?)
    }

    pub async fn get_tag_by_id(&self, id: String) -> Result<Value> {
        let req = TagByIdRequest::builder().id(id).build();
        to_value(&self.gamma.tag_by_id(&req).await.map_err(api_err)?)
    }

    pub async fn get_tag_by_slug(&self, slug: String) -> Result<Value> {
        let req = TagBySlugRequest::builder().slug(slug).build();
        to_value(&self.gamma.tag_by_slug(&req).await.map_err(api_err)?)
    }

    pub async fn related_tags(&self, id: String) -> Result<Value> {
        let req = RelatedTagsByIdRequest::builder().id(id).build();
        to_value(&self.gamma.tags_related_to_tag_by_id(&req).await.map_err(api_err)?)
    }

    // --- Series ----------------------------------------------------------

    pub async fn list_series(&self, limit: Option<i32>, offset: Option<i32>) -> Result<Value> {
        let req = SeriesListRequest::builder()
            .maybe_limit(limit)
            .maybe_offset(offset)
            .build();
        to_value(&self.gamma.series(&req).await.map_err(api_err)?)
    }

    pub async fn get_series_by_id(&self, id: String) -> Result<Value> {
        let req = SeriesByIdRequest::builder().id(id).build();
        to_value(&self.gamma.series_by_id(&req).await.map_err(api_err)?)
    }

    // --- Sports / Teams --------------------------------------------------

    pub async fn list_sports(&self) -> Result<Value> {
        to_value(&self.gamma.sports().await.map_err(api_err)?)
    }

    pub async fn list_teams(&self, limit: Option<i32>, offset: Option<i32>) -> Result<Value> {
        let req = TeamsRequest::builder()
            .maybe_limit(limit)
            .maybe_offset(offset)
            .build();
        to_value(&self.gamma.teams(&req).await.map_err(api_err)?)
    }

    // --- Search ----------------------------------------------------------

    pub async fn search(&self, query: String, limit_per_type: Option<i32>) -> Result<Value> {
        let req = SearchRequest::builder()
            .q(query)
            .maybe_limit_per_type(limit_per_type)
            .build();
        to_value(&self.gamma.search(&req).await.map_err(api_err)?)
    }
}

/// Normalize the SDK's error into an `anyhow::Error`.
fn api_err(e: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!("Polymarket Gamma API error: {e}")
}

fn to_value<T: Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value).context("serializing Gamma response")
}

/// Map a JSON array through `f`, leaving non-arrays untouched.
fn trim(raw: Value, f: fn(Value) -> Value) -> Value {
    match raw {
        Value::Array(items) => Value::Array(items.into_iter().map(f).collect()),
        other => other,
    }
}

fn pick(m: &Value, keys: &[&str]) -> Value {
    let mut out = serde_json::Map::new();
    for &k in keys {
        if let Some(v) = m.get(k) {
            out.insert(k.to_string(), v.clone());
        }
    }
    Value::Object(out)
}

/// Several Gamma fields (notably `outcomes` and `outcomePrices`) arrive as
/// JSON-encoded *strings* — the SDK round-trips them through a `JsonString`
/// serde adapter, so re-serializing yields `"[\"Yes\",\"No\"]"` instead of a
/// real array. Decode the named string fields in place so MCP clients get
/// usable arrays rather than quoted blobs.
fn decode_json_strings(value: &mut Value, keys: &[&str]) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    for &k in keys {
        let decoded = match obj.get(k) {
            Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok(),
            _ => None,
        };
        if let Some(decoded) = decoded {
            obj.insert(k.to_string(), decoded);
        }
    }
}

/// Decode the JSON-string fields carried by a single market object.
fn decode_market(value: &mut Value) {
    decode_json_strings(value, &["outcomes", "outcomePrices"]);
}

/// Decode the markets nested inside an event's `markets` array.
fn decode_event_markets(value: &mut Value) {
    if let Some(markets) = value.get_mut("markets").and_then(Value::as_array_mut) {
        for market in markets {
            decode_market(market);
        }
    }
}

fn summarize_market(m: Value) -> Value {
    let mut out = pick(
        &m,
        &[
            "id",
            "question",
            "slug",
            "outcomes",
            "outcomePrices",
            "volume",
            "liquidity",
            "active",
            "closed",
            "endDate",
            "conditionId",
        ],
    );
    decode_market(&mut out);
    out
}

fn summarize_event(e: Value) -> Value {
    pick(
        &e,
        &[
            "id",
            "title",
            "slug",
            "description",
            "volume",
            "liquidity",
            "active",
            "closed",
            "endDate",
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pick_selects_only_present_keys() {
        let v = json!({"a": 1, "b": 2, "c": 3});
        assert_eq!(pick(&v, &["a", "c", "missing"]), json!({"a": 1, "c": 3}));
    }

    #[test]
    fn trim_maps_arrays_and_passes_through_others() {
        let arr = json!([{"id": 1, "x": 9}, {"id": 2, "x": 9}]);
        assert_eq!(
            trim(arr, |m| pick(&m, &["id"])),
            json!([{"id": 1}, {"id": 2}])
        );
        let obj = json!({"id": 1});
        assert_eq!(trim(obj.clone(), |m| m), obj);
    }

    #[test]
    fn decode_json_strings_parses_encoded_arrays() {
        let mut v = json!({
            "outcomes": "[\"Yes\",\"No\"]",
            "outcomePrices": "[\"0.4\",\"0.6\"]",
            "other": 1,
        });
        decode_json_strings(&mut v, &["outcomes", "outcomePrices"]);
        assert_eq!(v["outcomes"], json!(["Yes", "No"]));
        assert_eq!(v["outcomePrices"], json!(["0.4", "0.6"]));
        assert_eq!(v["other"], json!(1));
    }

    #[test]
    fn decode_json_strings_ignores_missing_or_non_string() {
        let mut v = json!({"outcomes": ["Yes", "No"]});
        decode_json_strings(&mut v, &["outcomes", "outcomePrices"]);
        assert_eq!(v["outcomes"], json!(["Yes", "No"]));
    }

    #[test]
    fn summarize_market_decodes_and_drops_extra_fields() {
        let m = json!({
            "id": "1",
            "question": "Q?",
            "outcomes": "[\"Yes\",\"No\"]",
            "outcomePrices": "[\"0.4\",\"0.6\"]",
            "junk": "drop me",
        });
        let out = summarize_market(m);
        assert_eq!(out["outcomes"], json!(["Yes", "No"]));
        assert_eq!(out["outcomePrices"], json!(["0.4", "0.6"]));
        assert!(out.get("junk").is_none());
    }

    #[test]
    fn decode_event_markets_decodes_nested() {
        let mut event = json!({
            "id": "5",
            "markets": [
                {"id": "1", "outcomes": "[\"Yes\",\"No\"]"},
                {"id": "2", "outcomes": "[\"A\",\"B\"]"},
            ],
        });
        decode_event_markets(&mut event);
        assert_eq!(event["markets"][0]["outcomes"], json!(["Yes", "No"]));
        assert_eq!(event["markets"][1]["outcomes"], json!(["A", "B"]));
    }
}
