//! CLOB trading via the official Polymarket SDK (orders are EIP-712 signed).
//!
//! Points at the CLOB at whatever `clob_url` is given. With a private key the
//! client is authenticated and can trade and query your orders/fills; without
//! one it stays read-only (only the public book/price endpoints work). The
//! `#[tool]` wrappers live in `main.rs`; this module is the client + JSON mapping.

use std::str::FromStr;

use alloy::signers::Signer;
use alloy::signers::local::PrivateKeySigner;
use anyhow::{Context, Result, bail};
use polymarket_client_sdk_v2::auth::Normal;
use polymarket_client_sdk_v2::auth::state::{Authenticated, Unauthenticated};
use polymarket_client_sdk_v2::clob::types::request::{
    OrderBookSummaryRequest, OrdersRequest, PriceRequest, TradesRequest,
};
use polymarket_client_sdk_v2::clob::types::response::{
    CancelOrdersResponse, OpenOrderResponse, TradeResponse,
};
use polymarket_client_sdk_v2::clob::types::{OrderType as ClobOrderType, Side as ClobSide};
use polymarket_client_sdk_v2::clob::{Client, Config};
use polymarket_client_sdk_v2::types::{B256, DateTime, Decimal, U256, Utc};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

/// Polygon mainnet — required by the SDK's auth/signing (contract config).
const POLYGON: u64 = 137;

type AuthedClient = Client<Authenticated<Normal>>;

/// A CLOB client: authenticated (can trade and query your orders/fills) when a
/// private key was supplied, read-only (public book/price only) otherwise.
#[derive(Clone)]
enum Inner {
    ReadOnly(Client<Unauthenticated>),
    Trading {
        client: AuthedClient,
        signer: PrivateKeySigner,
    },
}

/// A CLOB client plus, when authenticated, the wallet that signs its orders.
#[derive(Clone)]
pub struct ClobHandle {
    inner: Inner,
}

impl ClobHandle {
    /// Connect to the CLOB at `clob_url`. With `private_key` (hex, `0x` optional)
    /// the client is authenticated for trading and order/fill queries; an empty
    /// or absent key leaves it read-only (public book/price endpoints only).
    pub async fn connect(clob_url: &str, private_key: Option<&str>) -> Result<Self> {
        let inner = match private_key.map(str::trim).filter(|k| !k.is_empty()) {
            Some(key) => {
                let signer = PrivateKeySigner::from_str(key)
                    .context("parsing the private key (expected hex, 0x optional)")?
                    .with_chain_id(Some(POLYGON));
                let client = Client::new(clob_url, Config::default()).map_err(sdk_err)?;
                let client = client
                    .authentication_builder(&signer)
                    .authenticate()
                    .await
                    .map_err(sdk_err)
                    .context("authenticating with the CLOB")?;
                Inner::Trading { client, signer }
            }
            None => Inner::ReadOnly(Client::new(clob_url, Config::default()).map_err(sdk_err)?),
        };
        Ok(Self { inner })
    }

    /// Whether this handle can place orders / query your orders & fills.
    pub fn is_authenticated(&self) -> bool {
        matches!(self.inner, Inner::Trading { .. })
    }

    /// The authenticated client + signer, or an error explaining how to enable it.
    fn authed(&self) -> Result<(&AuthedClient, &PrivateKeySigner)> {
        match &self.inner {
            Inner::Trading { client, signer } => Ok((client, signer)),
            Inner::ReadOnly(_) => bail!(
                "CLOB is read-only — set --private-key (or the PRIVATE_KEY env var) \
                 to a funded wallet to place orders or query your orders and fills"
            ),
        }
    }

    pub async fn place_order(&self, args: PlaceOrderArgs) -> Result<Value> {
        let (client, signer) = self.authed()?;
        let token = parse_u256(&args.token_id).context("token_id")?;
        let side = parse_side(&args.side)?;
        let price = to_decimal(args.price).context("price")?;
        let size = to_decimal(args.size).context("size")?;
        let order_type = parse_order_type(args.order_type.as_deref())?;

        let mut builder = client
            .limit_order()
            .token_id(token)
            .side(side)
            .price(price)
            .size(size)
            .order_type(order_type);
        if let Some(exp) = args.expiration {
            let dt = DateTime::<Utc>::from_timestamp(exp, 0)
                .context("expiration is not a valid unix timestamp")?;
            builder = builder.expiration(dt);
        }

        let r = builder
            .build_sign_and_post(signer)
            .await
            .map_err(sdk_err)?;
        Ok(json!({
            "success": r.success,
            "orderID": r.order_id,
            "status": r.status.to_string(),
            "makingAmount": r.making_amount.to_string(),
            "takingAmount": r.taking_amount.to_string(),
            "errorMsg": r.error_msg.clone().unwrap_or_default(),
            "tradeIds": r.trade_ids,
        }))
    }

    pub async fn cancel_order(&self, order_id: &str) -> Result<Value> {
        let (client, _) = self.authed()?;
        client
            .cancel_order(order_id)
            .await
            .map_err(sdk_err)
            .map(|c| cancel_json(&c))
    }

    pub async fn cancel_all(&self) -> Result<Value> {
        let (client, _) = self.authed()?;
        client
            .cancel_all_orders()
            .await
            .map_err(sdk_err)
            .map(|c| cancel_json(&c))
    }

    pub async fn get_order(&self, order_id: &str) -> Result<Value> {
        let (client, _) = self.authed()?;
        client
            .order(order_id)
            .await
            .map_err(sdk_err)
            .map(|o| open_order_json(&o))
    }

    pub async fn get_orders(&self, args: ListOrdersArgs) -> Result<Value> {
        let (client, _) = self.authed()?;
        let req = OrdersRequest::builder()
            .maybe_market(parse_opt_b256(args.market.as_deref())?)
            .maybe_asset_id(parse_opt_u256(args.token_id.as_deref())?)
            .build();
        let page = client.orders(&req, None).await.map_err(sdk_err)?;
        Ok(json!({
            "data": page.data.iter().map(open_order_json).collect::<Vec<_>>(),
            "next_cursor": page.next_cursor,
            "count": page.count,
        }))
    }

    pub async fn trades(&self, args: ListOrdersArgs) -> Result<Value> {
        let (client, _) = self.authed()?;
        let req = TradesRequest::builder()
            .maybe_market(parse_opt_b256(args.market.as_deref())?)
            .maybe_asset_id(parse_opt_u256(args.token_id.as_deref())?)
            .build();
        let page = client.trades(&req, None).await.map_err(sdk_err)?;
        Ok(json!({
            "data": page.data.iter().map(trade_json).collect::<Vec<_>>(),
            "next_cursor": page.next_cursor,
            "count": page.count,
        }))
    }

    pub async fn book(&self, token_id: &str) -> Result<Value> {
        let req = OrderBookSummaryRequest::builder()
            .token_id(parse_u256(token_id)?)
            .build();
        let book = match &self.inner {
            Inner::ReadOnly(c) => c.order_book(&req).await,
            Inner::Trading { client, .. } => client.order_book(&req).await,
        }
        .map_err(sdk_err)?;
        serde_json::to_value(&book).context("serializing order book")
    }

    pub async fn price(&self, token_id: &str, side: Option<&str>) -> Result<Value> {
        let side = parse_side(side.unwrap_or("buy"))?;
        let req = PriceRequest::builder()
            .token_id(parse_u256(token_id)?)
            .side(side)
            .build();
        let r = match &self.inner {
            Inner::ReadOnly(c) => c.price(&req).await,
            Inner::Trading { client, .. } => client.price(&req).await,
        }
        .map_err(sdk_err)?;
        Ok(json!({ "price": r.price.to_string() }))
    }
}

// --- tool argument types ----------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PlaceOrderArgs {
    /// Token / outcome id to trade (a market's `clobTokenIds` entry).
    pub token_id: String,
    /// "BUY" or "SELL".
    pub side: String,
    /// Limit price as a probability between 0 and 1 (≤ the market tick size's decimals).
    pub price: f64,
    /// Number of shares (≤ 2 decimal places).
    pub size: f64,
    /// Order type: GTC (default), GTD, FOK, or FAK.
    pub order_type: Option<String>,
    /// GTD expiry as a unix timestamp (seconds). Required for GTD.
    pub expiration: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct OrderIdArgs {
    /// The order id returned by `place_order`.
    pub order_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListOrdersArgs {
    /// Filter by market `condition_id` (0x…).
    pub market: Option<String>,
    /// Filter by token id.
    pub token_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TokenArgs {
    /// Token / outcome id.
    pub token_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PriceArgs {
    pub token_id: String,
    /// "buy" or "sell". Defaults to "buy".
    pub side: Option<String>,
}

// --- response mappers (SDK types are Deserialize-only) ----------------------

fn open_order_json(o: &OpenOrderResponse) -> Value {
    json!({
        "id": o.id,
        "status": o.status.to_string(),
        "side": o.side.to_string(),
        "market": o.market.to_string(),
        "assetId": o.asset_id.to_string(),
        "price": o.price.to_string(),
        "originalSize": o.original_size.to_string(),
        "sizeMatched": o.size_matched.to_string(),
        "outcome": o.outcome,
        "orderType": o.order_type.to_string(),
        "createdAt": o.created_at.timestamp(),
        "expiration": o.expiration.timestamp(),
    })
}

fn trade_json(t: &TradeResponse) -> Value {
    json!({
        "id": t.id,
        "market": t.market.to_string(),
        "assetId": t.asset_id.to_string(),
        "side": t.side.to_string(),
        "price": t.price.to_string(),
        "size": t.size.to_string(),
        "status": t.status.to_string(),
        "matchTime": t.match_time.timestamp(),
    })
}

fn cancel_json(c: &CancelOrdersResponse) -> Value {
    json!({ "canceled": c.canceled, "notCanceled": c.not_canceled })
}

// --- arg parsing ------------------------------------------------------------

fn parse_side(s: &str) -> Result<ClobSide> {
    match s.trim().to_ascii_uppercase().as_str() {
        "BUY" => Ok(ClobSide::Buy),
        "SELL" => Ok(ClobSide::Sell),
        other => bail!("side must be BUY or SELL, got {other:?}"),
    }
}

fn parse_order_type(s: Option<&str>) -> Result<ClobOrderType> {
    match s.map(|x| x.trim().to_ascii_uppercase()).as_deref() {
        None | Some("GTC") => Ok(ClobOrderType::GTC),
        Some("GTD") => Ok(ClobOrderType::GTD),
        Some("FOK") => Ok(ClobOrderType::FOK),
        Some("FAK") => Ok(ClobOrderType::FAK),
        Some(other) => bail!("order_type must be GTC/GTD/FOK/FAK, got {other:?}"),
    }
}

/// Token ids are decimal U256 strings.
fn parse_u256(s: &str) -> Result<U256> {
    U256::from_str_radix(s.trim(), 10).context("expected a decimal token id")
}

fn parse_opt_u256(s: Option<&str>) -> Result<Option<U256>> {
    s.filter(|x| !x.trim().is_empty()).map(parse_u256).transpose()
}

fn parse_opt_b256(s: Option<&str>) -> Result<Option<B256>> {
    s.filter(|x| !x.trim().is_empty())
        .map(|x| B256::from_str(x.trim()).context("expected a 0x condition id"))
        .transpose()
}

/// Build a `Decimal` from an f64 via its shortest string form, avoiding binary
/// float noise that would violate the market's tick/lot scale.
fn to_decimal(x: f64) -> Result<Decimal> {
    Decimal::from_str(&format!("{x}")).context("not a valid decimal")
}

fn sdk_err<E: std::fmt::Display>(e: E) -> anyhow::Error {
    anyhow::anyhow!("CLOB error: {e}")
}
