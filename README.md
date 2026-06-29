# polymarket-mcp

An [MCP](https://modelcontextprotocol.io) server for
[Polymarket](https://polymarket.com), built on the official
[`polymarket_client_sdk_v2`](https://crates.io/crates/polymarket_client_sdk_v2)
(`gamma` + `clob` features). It exposes three groups of tools, each with its own
configurable URL:

- **Gamma** discovery + **Data-API** analytics — read-only, hit the real
  Polymarket APIs (no key/wallet).
- **CLOB** trading — EIP-712-signed orders via the SDK, routed at `--clob-url`,
  which defaults to the real CLOB (`https://clob.polymarket.com`).

## Tools

| Tool | What it does |
|------|--------------|
| `search` | Full-text search across events, markets and profiles by topic. |
| `list_markets` | Browse markets; filters: `closed`, `order`, `ascending`, `tag_id`, paging. |
| `get_market` | Full detail for one market by `id` or `slug`. |
| `list_events` | Browse events (groups of related markets), same filters. |
| `get_event` | Full detail for one event (incl. its markets) by `id` or `slug`. |
| `list_tags` | List categories (Politics, Crypto, Sports…). |
| `get_tag` | One tag/category by `id` or `slug`. |
| `related_tags` | Tags related to a given tag id. |
| `list_series` | Recurring grouped events (e.g. weekly BTC, NFL). |
| `get_series` | One series by `id`. |
| `list_sports` | Supported sports metadata. |
| `list_teams` | Sports teams (name, league, abbreviation, logo). |

`list_markets`/`list_events` results are trimmed to the key fields (question,
outcomes, prices, volume, liquidity, dates); the `get_*` tools return the full
record. Outcome prices are probabilities between 0 and 1.

### Data API (wallet & market analytics)

These hit the public **Data API** (`https://data-api.polymarket.com`). Wallets
are 0x addresses; markets are referenced by their `conditionId` (from
`get_market`).

| Tool | What it does |
|------|--------------|
| `get_positions` | A wallet's current open positions. |
| `get_closed_positions` | A wallet's resolved positions (realized PnL). |
| `get_activity` | A wallet's on-chain activity feed (trades, splits, merges, redeems). |
| `get_portfolio_value` | A wallet's current USD portfolio value. |
| `get_trades` | Trade history — filter by `user`, or omit for the global feed. |
| `get_holders` | Largest holders of one or more markets (by `conditionId`). |
| `get_open_interest` | Open interest, optionally restricted to markets. |
| `get_live_volume` | Live volume for an event (by numeric event id). |
| `get_leaderboard` | Top traders by PnL/volume. |

> The Data tools call the REST API directly (returning raw JSON) rather than
> through the SDK's `data` client, whose response types are `Deserialize`-only
> and so can't be re-serialized for MCP output.

### CLOB (trading)

These go through `--clob-url` (the real CLOB by default). Orders are EIP-712
signed via the SDK. `token_id` is a market's `clobTokenIds` entry (from
`get_market`); prices are probabilities 0–1.

Trading requires a wallet: set `--private-key` (or the `PRIVATE_KEY` env var) to
the signing key of a funded Polymarket wallet. **Without it the CLOB is
read-only** — only `get_book`/`get_price` work; `place_order`, `cancel_order`/
`cancel_all`, and `get_order`/`get_orders`/`get_clob_trades` (your orders & fills)
return an error.

| Tool | What it does |
|------|--------------|
| `place_order` | Place an order (`token_id`, `side`, `price`, `size`, `order_type` GTC/GTD/FOK/FAK). |
| `cancel_order` | Cancel one resting order by id. |
| `cancel_all` | Cancel all resting orders. |
| `get_order` | One order by id. |
| `get_orders` | Active (open) orders; filter by market / token_id. |
| `get_clob_trades` | *Your* order fills (distinct from `get_trades`, the public market feed). |
| `get_book` | Live order book for a token. |
| `get_price` | Live best price for a token + side. |

## Build

```sh
cargo build --release
```

The binary lands at `target/release/polymarket-mcp.exe` (Windows) or
`target/release/polymarket-mcp` (macOS/Linux).

The macOS desktop app and the VS Code extension read the same `~/.codex/config.toml`
as the CLI, so the `[mcp_servers.polymarket]` block above covers all three —
there's no separate config to add. Restart the app after editing it.

## Try it

Ask LLM things like:

- "What are the highest-volume open markets on Polymarket right now?"
- "Search Polymarket for markets about the Fed and interest rates."
- "What's the current price on the sports markets?"

## Notes

- Logging goes to **stderr** (stdout is reserved for the JSON-RPC stream).
  Set `RUST_LOG=debug` for verbose logs.
- Responses from `list_*` are trimmed to the fields a model needs (question,
  outcomes, prices, volume, liquidity). `get_market` returns the full record.
