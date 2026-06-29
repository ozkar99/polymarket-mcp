//! Polymarket MCP server.
//!
//! Exposes Polymarket's public Gamma API to MCP clients (e.g. Claude) over
//! stdio, backed by the official `polymarket_client_sdk_v2` gamma client.

mod clob;
mod data;
mod polymarket;

use clap::Parser;
use clob::{ClobHandle, ListOrdersArgs, OrderIdArgs, PlaceOrderArgs, PriceArgs, TokenArgs};
use data::DataClient;
use polymarket::{ListFilters, PolymarketClient};
use rmcp::{
    ErrorData as McpError, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, Content, ServerCapabilities, ServerInfo},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use schemars::JsonSchema;
use serde::Deserialize;

/// One MCP server over Polymarket: read-only Gamma discovery + Data-API
/// analytics (hitting the real APIs), plus CLOB trading routed at `--clob-url`
/// (the real CLOB by default).
#[derive(Parser)]
#[command(name = "polymarket-mcp", version, about)]
struct Cli {
    /// Gamma API base URL.
    #[arg(long, env = "GAMMA_URL", default_value = "https://gamma-api.polymarket.com")]
    gamma_url: String,
    /// Data API base URL.
    #[arg(long, env = "DATA_URL", default_value = "https://data-api.polymarket.com")]
    data_url: String,
    /// CLOB base URL — the real CLOB by default.
    #[arg(long, env = "CLOB_URL", default_value = "https://clob.polymarket.com")]
    clob_url: String,
    /// Wallet private key (hex, `0x` optional) that signs CLOB orders. Leave
    /// empty for read-only CLOB access (public book/price only; no trading).
    #[arg(long, env = "PRIVATE_KEY", default_value = "", hide_env_values = true)]
    private_key: String,
}

// --- Tool argument types ----------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListMarketsArgs {
    /// Max markets to return (default 20, capped at 100).
    pub limit: Option<i32>,
    /// Number of markets to skip, for pagination.
    pub offset: Option<i32>,
    /// Include resolved/closed markets. Defaults to false (open only).
    pub closed: Option<bool>,
    /// Field to sort by, e.g. "volumeNum", "liquidityNum", "endDate".
    pub order: Option<String>,
    /// Sort ascending instead of descending.
    pub ascending: Option<bool>,
    /// Restrict to a category/tag id (see `list_tags`).
    pub tag_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListEventsArgs {
    /// Max events to return (default 20, capped at 100).
    pub limit: Option<i32>,
    pub offset: Option<i32>,
    /// Only open events. Defaults to true.
    pub active: Option<bool>,
    /// Include closed events. Defaults to false.
    pub closed: Option<bool>,
    pub order: Option<String>,
    pub ascending: Option<bool>,
    /// Restrict to a category/tag id (see `list_tags`).
    pub tag_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ByIdOrSlugArgs {
    /// Numeric id. Provide this OR `slug`.
    pub id: Option<String>,
    /// Slug. Provide this OR `id`.
    pub slug: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct IdArgs {
    /// Numeric id.
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PageArgs {
    /// Max items to return (capped at 100).
    pub limit: Option<i32>,
    /// Number of items to skip, for pagination.
    pub offset: Option<i32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchArgs {
    /// Free-text query, e.g. "presidential election" or "bitcoin".
    pub query: String,
    /// Max results per type (events/markets/profiles). Default 10, capped at 100.
    pub limit: Option<i32>,
}

// --- Data API argument types ---

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UserArgs {
    /// A 0x-prefixed wallet address.
    pub user: String,
    pub limit: Option<i32>,
    pub offset: Option<i32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TradesArgs {
    /// Optional 0x wallet address to filter trades by; omit for the global feed.
    pub user: Option<String>,
    pub limit: Option<i32>,
    pub offset: Option<i32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct HoldersArgs {
    /// One or more market `conditionId`s (0x...), from `get_market`.
    pub markets: Vec<String>,
    pub limit: Option<i32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PortfolioValueArgs {
    /// A 0x-prefixed wallet address.
    pub user: String,
    /// Optional market `conditionId`s to restrict the valuation to.
    pub markets: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MarketsFilterArgs {
    /// Optional market `conditionId`s (0x...) to restrict to; omit for all.
    pub markets: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LiveVolumeArgs {
    /// Numeric event id (e.g. from `list_events`/`get_event`'s `id`).
    pub id: u64,
}

// --- Server -----------------------------------------------------------------

#[derive(Clone)]
pub struct Polymarket {
    client: PolymarketClient,
    data: DataClient,
    /// CLOB client; `None` until `connect_clob` succeeds (read-only tools still
    /// work without it).
    clob: Option<ClobHandle>,
    // Read by the #[tool_router]/#[tool_handler] macros, not by our code.
    #[allow(dead_code)]
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl Polymarket {
    /// Build the read-only Gamma + Data clients (no network). CLOB is connected
    /// separately via [`Polymarket::connect_clob`].
    pub fn new(gamma_url: &str, data_url: &str) -> anyhow::Result<Self> {
        Ok(Self {
            client: PolymarketClient::new(gamma_url)?,
            data: DataClient::new(data_url.to_string()),
            clob: None,
            tool_router: Self::tool_router(),
        })
    }

    /// Connect the CLOB client at `clob_url`. A non-empty `private_key`
    /// authenticates for trading; otherwise the client is read-only.
    pub async fn connect_clob(&mut self, clob_url: &str, private_key: &str) -> anyhow::Result<()> {
        self.clob = Some(ClobHandle::connect(clob_url, Some(private_key)).await?);
        Ok(())
    }

    #[tool(
        description = "List Polymarket prediction markets with optional filters. Defaults to the 20 highest-volume open markets. Each result includes the question, outcomes, current prices, volume and liquidity. Filter by `tag_id` to restrict to a category."
    )]
    async fn list_markets(
        &self,
        Parameters(args): Parameters<ListMarketsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let filters = ListFilters {
            limit: Some(clamp_limit(args.limit, 20)),
            offset: args.offset,
            order: Some(args.order.unwrap_or_else(|| "volumeNum".to_string())),
            ascending: Some(args.ascending.unwrap_or(false)),
            closed: Some(args.closed.unwrap_or(false)),
            tag_id: args.tag_id,
            ..Default::default()
        };
        json_result(self.client.list_markets(&filters).await)
    }

    #[tool(
        description = "Get full details for a single market by numeric `id` or by `slug`. Provide exactly one."
    )]
    async fn get_market(
        &self,
        Parameters(args): Parameters<ByIdOrSlugArgs>,
    ) -> Result<CallToolResult, McpError> {
        let result = match (args.id, args.slug) {
            (Some(_), Some(_)) => return Err(both_id_and_slug()),
            (Some(id), None) => self.client.get_market_by_id(id).await,
            (None, Some(slug)) => self.client.get_market_by_slug(slug).await,
            (None, None) => return Err(missing_id_or_slug()),
        };
        json_result(result)
    }

    #[tool(
        description = "List Polymarket events (groups of related markets, e.g. an election) with optional filters. Defaults to the 20 highest-volume open events. Filter by `tag_id` to restrict to a category."
    )]
    async fn list_events(
        &self,
        Parameters(args): Parameters<ListEventsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let filters = ListFilters {
            limit: Some(clamp_limit(args.limit, 20)),
            offset: args.offset,
            order: Some(args.order.unwrap_or_else(|| "volumeNum".to_string())),
            ascending: Some(args.ascending.unwrap_or(false)),
            closed: Some(args.closed.unwrap_or(false)),
            active: Some(args.active.unwrap_or(true)),
            tag_id: args.tag_id,
        };
        json_result(self.client.list_events(&filters).await)
    }

    #[tool(
        description = "Get full details for a single event (including its markets) by numeric `id` or by `slug`. Provide exactly one."
    )]
    async fn get_event(
        &self,
        Parameters(args): Parameters<ByIdOrSlugArgs>,
    ) -> Result<CallToolResult, McpError> {
        let result = match (args.id, args.slug) {
            (Some(_), Some(_)) => return Err(both_id_and_slug()),
            (Some(id), None) => self.client.get_event_by_id(id).await,
            (None, Some(slug)) => self.client.get_event_by_slug(slug).await,
            (None, None) => return Err(missing_id_or_slug()),
        };
        json_result(result)
    }

    #[tool(
        description = "List Polymarket tags (categories like Politics, Crypto, Sports). Use the returned tag ids to filter `list_markets`/`list_events`."
    )]
    async fn list_tags(
        &self,
        Parameters(args): Parameters<PageArgs>,
    ) -> Result<CallToolResult, McpError> {
        json_result(self.client.list_tags(clamp_opt_limit(args.limit), args.offset).await)
    }

    #[tool(description = "Get a single tag/category by numeric `id` or by `slug`. Provide exactly one.")]
    async fn get_tag(
        &self,
        Parameters(args): Parameters<ByIdOrSlugArgs>,
    ) -> Result<CallToolResult, McpError> {
        let result = match (args.id, args.slug) {
            (Some(_), Some(_)) => return Err(both_id_and_slug()),
            (Some(id), None) => self.client.get_tag_by_id(id).await,
            (None, Some(slug)) => self.client.get_tag_by_slug(slug).await,
            (None, None) => return Err(missing_id_or_slug()),
        };
        json_result(result)
    }

    #[tool(description = "List tags related to a given tag id — useful for discovering adjacent categories.")]
    async fn related_tags(
        &self,
        Parameters(args): Parameters<IdArgs>,
    ) -> Result<CallToolResult, McpError> {
        json_result(self.client.related_tags(args.id).await)
    }

    #[tool(description = "List Polymarket series — recurring grouped events, e.g. weekly BTC price or NFL games.")]
    async fn list_series(
        &self,
        Parameters(args): Parameters<PageArgs>,
    ) -> Result<CallToolResult, McpError> {
        json_result(self.client.list_series(clamp_opt_limit(args.limit), args.offset).await)
    }

    #[tool(description = "Get a single series by numeric `id`.")]
    async fn get_series(
        &self,
        Parameters(args): Parameters<IdArgs>,
    ) -> Result<CallToolResult, McpError> {
        json_result(self.client.get_series_by_id(args.id).await)
    }

    #[tool(description = "List sports metadata Polymarket supports (leagues, resolution sources, associated tags/series).")]
    async fn list_sports(&self) -> Result<CallToolResult, McpError> {
        json_result(self.client.list_sports().await)
    }

    #[tool(description = "List sports teams known to Polymarket (name, league, abbreviation, logo).")]
    async fn list_teams(
        &self,
        Parameters(args): Parameters<PageArgs>,
    ) -> Result<CallToolResult, McpError> {
        json_result(self.client.list_teams(clamp_opt_limit(args.limit), args.offset).await)
    }

    #[tool(
        description = "Full-text search across Polymarket events, markets and profiles. Use this to find markets by topic when you don't know the exact slug or id."
    )]
    async fn search(
        &self,
        Parameters(args): Parameters<SearchArgs>,
    ) -> Result<CallToolResult, McpError> {
        json_result(self.client.search(args.query, Some(clamp_limit(args.limit, 10))).await)
    }

    // --- Data API ---

    #[tool(description = "Get the current open positions held by a wallet (0x address).")]
    async fn get_positions(
        &self,
        Parameters(args): Parameters<UserArgs>,
    ) -> Result<CallToolResult, McpError> {
        json_result(self.data.positions(&args.user, clamp_opt_limit(args.limit), args.offset).await)
    }

    #[tool(description = "Get a wallet's closed/resolved positions (realized PnL).")]
    async fn get_closed_positions(
        &self,
        Parameters(args): Parameters<UserArgs>,
    ) -> Result<CallToolResult, McpError> {
        json_result(self.data.closed_positions(&args.user, clamp_opt_limit(args.limit), args.offset).await)
    }

    #[tool(description = "Get trade history. Pass a `user` wallet to filter, or omit for the global feed.")]
    async fn get_trades(
        &self,
        Parameters(args): Parameters<TradesArgs>,
    ) -> Result<CallToolResult, McpError> {
        json_result(self.data.trades(args.user.as_deref(), clamp_opt_limit(args.limit), args.offset).await)
    }

    #[tool(description = "Get a wallet's on-chain activity feed (trades, splits, merges, redeems, rewards).")]
    async fn get_activity(
        &self,
        Parameters(args): Parameters<UserArgs>,
    ) -> Result<CallToolResult, McpError> {
        json_result(self.data.activity(&args.user, clamp_opt_limit(args.limit), args.offset).await)
    }

    #[tool(description = "Get the largest holders of one or more markets, by `conditionId`.")]
    async fn get_holders(
        &self,
        Parameters(args): Parameters<HoldersArgs>,
    ) -> Result<CallToolResult, McpError> {
        if args.markets.is_empty() {
            return Err(McpError::invalid_params(
                "provide at least one market `conditionId`",
                None,
            ));
        }
        json_result(self.data.holders(args.markets, clamp_opt_limit(args.limit)).await)
    }

    #[tool(description = "Get the current USD portfolio value of a wallet, optionally restricted to specific markets.")]
    async fn get_portfolio_value(
        &self,
        Parameters(args): Parameters<PortfolioValueArgs>,
    ) -> Result<CallToolResult, McpError> {
        json_result(self.data.portfolio_value(&args.user, args.markets).await)
    }

    #[tool(description = "Get the Polymarket trader leaderboard (top traders by PnL/volume).")]
    async fn get_leaderboard(
        &self,
        Parameters(args): Parameters<PageArgs>,
    ) -> Result<CallToolResult, McpError> {
        json_result(self.data.leaderboard(clamp_opt_limit(args.limit), args.offset).await)
    }

    #[tool(description = "Get open interest, optionally restricted to specific markets by `conditionId`.")]
    async fn get_open_interest(
        &self,
        Parameters(args): Parameters<MarketsFilterArgs>,
    ) -> Result<CallToolResult, McpError> {
        json_result(self.data.open_interest(args.markets).await)
    }

    #[tool(description = "Get live trading volume for an event (and its markets) by numeric event id.")]
    async fn get_live_volume(
        &self,
        Parameters(args): Parameters<LiveVolumeArgs>,
    ) -> Result<CallToolResult, McpError> {
        json_result(self.data.live_volume(args.id).await)
    }

    // --- CLOB (trading; routed at --clob-url, the real CLOB) ---

    #[tool(
        description = "Place an order on the CLOB. The order is EIP-712 signed and posted as a live order. Requires a configured wallet (PRIVATE_KEY); errors if the CLOB is read-only. Returns the order id and status."
    )]
    async fn place_order(
        &self,
        Parameters(args): Parameters<PlaceOrderArgs>,
    ) -> Result<CallToolResult, McpError> {
        match &self.clob {
            Some(c) => json_result(c.place_order(args).await),
            None => Ok(clob_unavailable()),
        }
    }

    #[tool(description = "Cancel a single resting CLOB order by its id.")]
    async fn cancel_order(
        &self,
        Parameters(args): Parameters<OrderIdArgs>,
    ) -> Result<CallToolResult, McpError> {
        match &self.clob {
            Some(c) => json_result(c.cancel_order(&args.order_id).await),
            None => Ok(clob_unavailable()),
        }
    }

    #[tool(description = "Cancel all resting CLOB orders.")]
    async fn cancel_all(&self) -> Result<CallToolResult, McpError> {
        match &self.clob {
            Some(c) => json_result(c.cancel_all().await),
            None => Ok(clob_unavailable()),
        }
    }

    #[tool(description = "Get a single CLOB order by its id.")]
    async fn get_order(
        &self,
        Parameters(args): Parameters<OrderIdArgs>,
    ) -> Result<CallToolResult, McpError> {
        match &self.clob {
            Some(c) => json_result(c.get_order(&args.order_id).await),
            None => Ok(clob_unavailable()),
        }
    }

    #[tool(description = "List active (open) CLOB orders. Filter by market or token_id.")]
    async fn get_orders(
        &self,
        Parameters(args): Parameters<ListOrdersArgs>,
    ) -> Result<CallToolResult, McpError> {
        match &self.clob {
            Some(c) => json_result(c.get_orders(args).await),
            None => Ok(clob_unavailable()),
        }
    }

    #[tool(description = "List your CLOB order fills (trades). Filter by market or token_id. (Distinct from `get_trades`, the public market trade feed.)")]
    async fn get_clob_trades(
        &self,
        Parameters(args): Parameters<ListOrdersArgs>,
    ) -> Result<CallToolResult, McpError> {
        match &self.clob {
            Some(c) => json_result(c.trades(args).await),
            None => Ok(clob_unavailable()),
        }
    }

    #[tool(description = "Get the live CLOB order book for a token.")]
    async fn get_book(
        &self,
        Parameters(args): Parameters<TokenArgs>,
    ) -> Result<CallToolResult, McpError> {
        match &self.clob {
            Some(c) => json_result(c.book(&args.token_id).await),
            None => Ok(clob_unavailable()),
        }
    }

    #[tool(description = "Get the live best CLOB price for a token and side (buy/sell).")]
    async fn get_price(
        &self,
        Parameters(args): Parameters<PriceArgs>,
    ) -> Result<CallToolResult, McpError> {
        match &self.clob {
            Some(c) => json_result(c.price(&args.token_id, args.side.as_deref()).await),
            None => Ok(clob_unavailable()),
        }
    }

}

/// Tool result returned when the CLOB client failed to connect at startup.
fn clob_unavailable() -> CallToolResult {
    CallToolResult::error(vec![Content::text(
        "CLOB client unavailable — could not reach --clob-url at startup. \
         Is the CLOB reachable?"
            .to_string(),
    )])
}

#[tool_handler]
impl ServerHandler for Polymarket {
    fn get_info(&self) -> ServerInfo {
        // ServerInfo is #[non_exhaustive]; start from the default and override fields.
        let mut info = ServerInfo::default();
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        // Default server_info bakes in rmcp's own name; report ours instead.
        info.server_info.name = env!("CARGO_PKG_NAME").to_string();
        info.server_info.version = env!("CARGO_PKG_VERSION").to_string();
        let clob_mode = match &self.clob {
            Some(c) if c.is_authenticated() => {
                "CLOB is authenticated: trading and your-order/fill queries are enabled."
            }
            Some(_) => {
                "CLOB is read-only (no PRIVATE_KEY): only `get_book`/`get_price` work; \
                 `place_order`, `cancel_*`, `get_order`/`get_orders`/`get_clob_trades` will error."
            }
            None => "CLOB is unavailable (could not connect at startup).",
        };
        info.instructions = Some(format!(
            "Polymarket: discovery, analytics, and CLOB trading. Discovery (Gamma): `search`, \
             `list_markets`/`list_events` (filter by `tag_id` from `list_tags`), \
             `get_market`/`get_event`. Analytics (Data API): `get_positions`/`get_activity`/\
             `get_portfolio_value` for a wallet (0x), `get_holders`/`get_open_interest` for a \
             market (`conditionId`), `get_trades`/`get_leaderboard` overall. Trading (CLOB): \
             `place_order`, `cancel_order`/`cancel_all`, \
             `get_order`/`get_orders`, `get_clob_trades` (your fills), `get_book`/`get_price`. \
             {clob_mode} \
             Outcome prices are probabilities 0-1; token_id is a market's clobTokenIds entry."
        ));
        info
    }
}

fn missing_id_or_slug() -> McpError {
    McpError::invalid_params("provide either `id` or `slug`", None)
}

fn both_id_and_slug() -> McpError {
    McpError::invalid_params("provide `id` or `slug`, not both", None)
}

/// Clamp a user-supplied limit into `1..=100`, applying `default` when absent.
fn clamp_limit(limit: Option<i32>, default: i32) -> i32 {
    limit.unwrap_or(default).clamp(1, 100)
}

/// Clamp an optional limit into `1..=100`, preserving `None` so the upstream
/// API falls back to its own default.
fn clamp_opt_limit(limit: Option<i32>) -> Option<i32> {
    limit.map(|l| l.clamp(1, 100))
}

/// Turn an `anyhow::Result<Value>` into a tool result: pretty JSON on success,
/// an MCP tool error (not a transport error) on failure.
fn json_result(result: anyhow::Result<serde_json::Value>) -> Result<CallToolResult, McpError> {
    match result {
        Ok(value) => {
            let text = serde_json::to_string_pretty(&value)
                .unwrap_or_else(|e| format!("<failed to serialize response: {e}>"));
            Ok(CallToolResult::success(vec![Content::text(text)]))
        }
        Err(e) => Ok(CallToolResult::error(vec![Content::text(format!(
            "{e:#}"
        ))])),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Logs go to stderr so they don't corrupt the stdio JSON-RPC stream.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let trading = !cli.private_key.trim().is_empty();
    tracing::info!(
        gamma = %cli.gamma_url, data = %cli.data_url, clob = %cli.clob_url, trading,
        "starting polymarket-mcp server on stdio"
    );

    let mut pm = Polymarket::new(&cli.gamma_url, &cli.data_url)?;
    if let Err(e) = pm.connect_clob(&cli.clob_url, &cli.private_key).await {
        // Non-fatal: read-only Gamma/Data tools still work without the CLOB.
        tracing::warn!("CLOB connect to {} failed ({e:#}); CLOB tools unavailable", cli.clob_url);
    } else if !trading {
        tracing::info!("no PRIVATE_KEY set; CLOB is read-only (book/price only, no trading)");
    }

    let service = pm.serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_limit_clamps_and_defaults() {
        assert_eq!(clamp_limit(None, 20), 20);
        assert_eq!(clamp_limit(Some(50), 20), 50);
        assert_eq!(clamp_limit(Some(5000), 20), 100);
        assert_eq!(clamp_limit(Some(0), 20), 1);
        assert_eq!(clamp_limit(Some(-3), 20), 1);
    }

    #[test]
    fn clamp_opt_limit_preserves_none() {
        assert_eq!(clamp_opt_limit(None), None);
        assert_eq!(clamp_opt_limit(Some(5000)), Some(100));
        assert_eq!(clamp_opt_limit(Some(0)), Some(1));
        assert_eq!(clamp_opt_limit(Some(42)), Some(42));
    }

    // These validation paths return before any network I/O.

    #[tokio::test]
    async fn get_market_rejects_both_id_and_slug() {
        let pm = Polymarket::new("https://gamma-api.polymarket.com", "https://data-api.polymarket.com").unwrap();
        let res = pm
            .get_market(Parameters(ByIdOrSlugArgs {
                id: Some("1".into()),
                slug: Some("x".into()),
            }))
            .await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn get_market_rejects_neither_id_nor_slug() {
        let pm = Polymarket::new("https://gamma-api.polymarket.com", "https://data-api.polymarket.com").unwrap();
        let res = pm
            .get_market(Parameters(ByIdOrSlugArgs {
                id: None,
                slug: None,
            }))
            .await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn get_holders_rejects_empty_markets() {
        let pm = Polymarket::new("https://gamma-api.polymarket.com", "https://data-api.polymarket.com").unwrap();
        let res = pm
            .get_holders(Parameters(HoldersArgs {
                markets: vec![],
                limit: None,
            }))
            .await;
        assert!(res.is_err());
    }
}
