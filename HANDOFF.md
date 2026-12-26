# Tradedeck: handoff notes

Saved 2026-12-19. Resume from here.

## Goal
Build an original, Linux-native day-trading dashboard in Rust, inspired by the *category* of tool that Scalpel (a commercial Windows IBKR app) belongs to. It must not copy Scalpel's code, colors, layout or scoring logic. Own name: **Tradedeck**.

## Boundaries agreed in the conversation
- OK: static analysis of the uploaded `Scalpel-windows-x64.exe` to learn what the tool is, which public data sources it uses and which IBKR scan codes it subscribes to.
- Not OK: decompiling or cloning its code, look, scoring weights or thresholds. Do not bypass its licence.
- The user does not care about IBKR news. Leave it out.

## What the analysis found (facts only)
- Rust 64-bit Windows GUI (`iced` + `wgpu`, WebView2 for TradingView lightweight-charts). Unsigned. No malicious indicators found. Static analysis only; never executed.
- SHA-256: `68cb1b60770c77d89cfbe5e57dd26117a03e4060f11a3cd1a45656f1627089f7`
- Licence is tied to the machine ID and activated against the vendor's server. Updater is signed.
- **IBKR scan codes it subscribes to:** `TOP_PERC_GAIN`, `SCAN_stVolumeVsAvg3min_DESC`, `HALTED`, `HOT_BY_VOLUME`, `HIGH_OPEN_GAP`. Scan filters (price, volume, market cap, stock type) are user settings. Location looked like US stocks (`STK.US.MH`, unverified). Verify all codes with `reqScannerParameters` in TWS.
- **Enrichment sources (all public or documented):**
  - IBKR shortable-shares/borrow file (IBKR FTP) -> hard-to-short flag, squeeze pressure
  - SEC EDGAR: 8-K, 10-Q, 10-K, S-1, S-3, 424B filings; `company_tickers.json`; XBRL company facts (shares outstanding) -> dilution/offering flags
  - FINRA: consolidated short interest, daily Reg SHO short volume
  - Nasdaq Trader halt data (including LULD volatility pauses)
  - Live feed: relative volume, high-of-day momentum, "running up" setups
- Scanner list columns it shows: rank, symbol, % change, intel flag, squeeze, relative volume, shares out, market cap.

## Planned design (mine, not Scalpel's)
1. Scan stage: the IBKR scan codes above via `rust-ibapi`, with configurable filters.
2. Enrichment: float/shares from EDGAR, short interest from FINRA, shortability from the borrow file, halt flag from Nasdaq.
3. Catalyst and risk: recent 8-K/offering filings and a dilution-risk flag.
4. Ranking: transparent, user-tunable score (relative volume, % change, float tightness, catalyst, dilution).
5. App features: candlestick chart with EMA/VWAP/volume, watchlist, risk-based order ticket (risk $ / stop distance -> shares), hotkeys, trailing stops, daily-loss kill switch, positions/fills/log tables, CSV export, simulator feed and paper broker. A `Broker` trait so an IBKR backend can be added.

## State of the code (`/home/claude/tradedeck`)
- `cargo init` done; `eframe` (0.38.1) added to `Cargo.toml`. Edition 2024, Rust 1.97 is installed.
- Written: `src/model.rs` (Candle, Side, Fill, Position with fill/flip logic and unit tests). Not yet compiled or tested.
- Not yet written: indicators (EMA/ATR/VWAP), risk sizing, trailing stop, broker trait + sim broker, engine, sim feed + candle builder, egui UI, scanner module, README.

## Next steps
1. Add `mod` declarations (`lib.rs`/`main.rs`), then write the remaining core modules with tests; run `cargo test`.
2. Build the egui UI (chart, ticket, positions, scanner panel); fix any eframe 0.38 API changes at compile time.
3. Scanner: define a `ScanSource` trait, a simulated source first, then the SEC/FINRA/Nasdaq enrichment (testable here) and the IBKR source (needs the user's TWS to test).
4. `cargo build --release`, package, deliver.

## Feature: Market Depth panel (requested 2026-12-19)
User supplied a reference screenshot of a Level 2 panel. Reproduce the *functionality* only. Use my own layout, fonts and palette, not the reference's.

Required elements:
1. **Level 2 book:** bids and asks with price, size and venue/MMID (exchange or market-maker ID), best bid/ask header, bid vol, ask vol, spread in $ and %.
2. **Imbalance:** bar plus %, computed as (bidSize - askSize) / (bidSize + askSize) over the top N levels (N configurable, default 5; also offer top-of-book only). Positive = bid-heavy. Plus order-flow **delta** (buy volume minus sell volume) over 10s / 1m / 5m windows. Optional later: "hidden seller refilling at the offer" iceberg hint (repeated prints at the ask while displayed size does not shrink).
3. **Open-position banner:** slim bar above the book. Shows side, qty, average price and unrealized P&L ($ and %). **Green when P&L >= 0, red when negative.** Hidden when flat. Include a flatten button.
4. **Time and sales:** price, size and time. **Green when the trade price is at or above the ask (buyer lifting the offer); red when at or below the bid (seller hitting the bid); neutral when between.** Classify against the quote in force at trade time. Highlight large prints (size threshold configurable).

Implementation notes:
- Data model: `DepthBook { bids, asks }` of `Level { price, size, venue }`; `Trade { ts, price, size, side_hint }`; `Quote { bid, ask, bid_size, ask_size }`. Delta windows kept in a ring buffer of classified trades.
- Pure functions for imbalance, delta and trade classification, with unit tests (testable here).
- Simulator generates a book and trades so the panel works without a broker.
- IBKR backend: `reqMktDepth` (smart depth for aggregated book; exchange-level venue IDs need the user's L2 market-data subscription) and tick-by-tick `AllLast` / `BidAsk` for time and sales. Cannot be tested here; needs the user's TWS.
- Venue colouring: optional, user-chosen palette per venue.

## Update 2026-12-19 (later): agreed depth layout, font and hidden-order detector

### Mockup (approved direction: "much better")
- Live at https://claude.ai/artifact/MHDhd1dkcYrsiwhZB7ArXx ("Tradedeck market depth mockup", Design canvas). Source copy saved in `mockup/Main.dc.html` and `mockup/canvas.json` (the font URL inside points at that artifact's uploaded asset; in the app use the bundled file instead).
- Layout, top to bottom: header (symbol, price, OHLC/VWAP/volume); open-position banner; then two columns.
  - Left column: imbalance card (diverging bar, % over the top 5 price levels, delta chips 10s/1m/5m, hidden-order note), then the depth card.
  - Right column: time and sales, with an "at ask / at bid / between" legend.
- **Depth is horizontal:** bids on the left as EXCH | SIZE | PRICE, asks on the right as PRICE | SIZE | EXCH, best prices meeting in the middle. One row per exchange quote. **Every price level has its own background tint** (rows at the same price share one; neighbours differ; bid and ask palettes offset). Tints are muted blues, purples, ambers, greens, plums, deliberately not green/red because those mean buy/sell elsewhere. A strip above shows best bid x size, spread ($ and %), best ask x size.
- Position banner: green when P&L >= 0, red when negative; side, qty, average, mark, P&L $ and %, Flatten button; hidden when flat.
- Time and sales: green at/above ask, red at/below bid, grey between, plus an ASK/BID/MID text tag (colour is not the only signal); large prints (>= 2,000 sh, configurable) get a tinted row and larger text.

### Font
- **Kibernetyk Mono Regular** (user-supplied) saved at `assets/fonts/KibernetykMono-Regular.ttf`. Licence: SIL Open Font License 1.1 (c) 2026 The Kibernetyk Mono Project Authors, https://github.com/PavloKilko/KibernetykMono. Bundle the font with its licence text in the app and keep the copyright notice.
- Regular weight only: do not use bold on it (faux bold looks smeared); emphasise with size or colour. Missing glyphs: Δ, ●, ◀, ▶ (use another font or drawn shapes). Covers digits, + − × · % and Latin letters. Used for numbers, prices, sizes and exchange codes; Inter (or any clean sans) for labels. In `egui`, load it with `FontDefinitions` from the embedded bytes.

### Hidden-order ("iceberg") detector, with exchange attribution
Heuristic only; always say "possible" and show the evidence.
1. Track, per exchange and per price on each side, the displayed size and the trades printed there.
2. A **refill** = the level is traded through (executed >= displayed) yet comes back with a similar displayed size.
3. Flag when refills >= N within T seconds and cumulative executed >= K x displayed size. Defaults to be tuned on live data; N, T, K are settings.
4. Output: side, price, **exchange**, refill count, shares executed. The UI outlines that exchange row in the depth table (amber outline + layers icon) and prints e.g. "Possible hidden seller · IEX @ 5.71 · 6 refills, 1,280 sh executed". Same logic on the bid gives "hidden buyer".
5. Clear when the level is consumed or price moves away.
- Needs venue-level depth (L2 subscription) and tick-by-tick trades carrying the exchange. Keep a mapping table between trade-feed exchange codes and depth-feed codes; verify against the user's TWS. Without venue-level depth it can only say a hidden order may exist, not where.
- Write it as a pure function with unit tests on synthetic streams (refilling seller, normal level, market-maker re-quoting). The simulator should be able to generate an iceberg.
- Known false positives: market makers re-quoting, several participants at one price.

### Scanner scope reminder
The user cares most about the stock scanner. Design is in the "Planned design" section above (IBKR scan codes TOP_PERC_GAIN, SCAN_stVolumeVsAvg3min_DESC, HALTED, HOT_BY_VOLUME, HIGH_OPEN_GAP; enrichment from SEC EDGAR, FINRA, Nasdaq halts, IBKR borrow file; own ranking). The user does not want IBKR news.

## Files in this folder
- `HANDOFF.md` (this file), `Cargo.toml`, `src/model.rs` (only module written so far, uncompiled)
- `assets/fonts/KibernetykMono-Regular.ttf`
- `mockup/Main.dc.html` (depth panel), `mockup/Workspace.dc.html` (final full workspace, now with the target line), `mockup/Draggable.dc.html` (interactive draggable-lines prototype), `mockup/canvas.json` (note: the live canvas index has since gained page entries; the file here is the older copy)

## FINAL workspace layout (supersedes earlier layout notes; user: "I like this setup a lot")

Mockup artboard "Workspace layout" (1920x1150) in https://claude.ai/artifact/MHDhd1dkcYrsiwhZB7ArXx. Source: `mockup/Workspace.dc.html`. Palette and font as above (Kibernetyk Mono for data, Inter for labels). All numbers, tickers and charts in it are placeholders/generated.

**Structure**
- **Account banner (full width, 44px, one row):** account id + PAPER tag + TWS status; **BALANCE** (net liquidation, placed left of Net P&L); **NET P&L** (large) = realized + unrealized - commissions; **REALIZED**; **UNREALIZED**; **COMMISSIONS**; trades and win rate; daily-loss-limit bar (kill switch) on the right. Colour by sign.
- **Left column, full height (480px): SCANNER.** Below the banner, left of everything else.
- **Main area to the right of the scanner, three rows:**
  1. Charts row (270px): **1m 48% | 5m 26% | 1D 26%**.
  2. Middle row (490px): **10s chart 48% | market depth 38% | time and sales 14%**. The 1m and 10s charts share the same width so their left and right edges line up between rows. (Only that boundary aligns; 5m/1D split the rest evenly, depth/T&S split it 38/14.)
  3. Bottom tabbed section (remaining height): tabs **Orders** and **Open positions**.

**Scanner column**
- Header: "SCANNER · N STOCKS", last update time, Filters button; chips for the five active IBKR scans (gainers, 3-min volume, hot by volume, high gap, halted).
- One **merged list** (not one list per scan), sortable by clicking headers (#, SYM, CHG%, RVOL, SQZ, FLOAT, MCAP), scrollable, sticky header. Columns: rank, symbol, % change, relative volume (x), squeeze score (highlight when high), intel tag, float, market cap. The symbol currently charted is highlighted.
- Intel tags: catalysts in blue (FDA, CLIN, MERGER, EARN, UPLIST, PR, 8-K); dilution risks in red (OFFER, RSPLIT); halted in amber (HALT).
- Merge design (mine): key every result by IBKR contract id; remember which scans it appears in and its rank in each; `HALTED` is a flag not a source (blocks buys); score = rank points from each scan + overlap bonus + own live metrics (% change, relative volume, gap) + squeeze pressure (borrow/short interest) + catalyst grade from filings, minus dilution/offering penalties; weights are user-tunable settings with a visible score breakdown; "sticky" retention for a few minutes so names don't flicker; expire stale entries; cap list length. IBKR limits (verify): about 50 rows per scan, about 10 concurrent scan subscriptions, market-data line limits.

**Charts** (1m, 5m, 10s, 1D): candlesticks (green up / red down), volume bars along the bottom, EMA 9 (violet), EMA 20 (cyan), VWAP (light dotted), position average price (blue dashed), trailing stop (orange dashed), right-hand price labels with a green last-price tag, time labels along the bottom. 1D shows EMA 20 only and no position lines. Custom painter; one `ChartView` parameterised by timeframe; one candle builder per timeframe fed from the same tick stream.

**Market depth panel** (top to bottom): compact open-position banner (green when P&L >= 0, red when negative); imbalance bar + % + delta chips (10s/1m/5m); one strip with best bid x size, spread ($ and %), best ask x size **(no "Bid"/"Spread"/"Ask" titles)**; horizontal tables: bids on the left as EXCH | SIZE | PRICE, asks on the right as PRICE | SIZE | EXCH, one row per exchange quote, **a different background tint per price level**; hidden-seller marker (amber outline + icon on the exact exchange row) and one evidence line.

**Time and sales (narrow, 14%):** two columns only, **price and size**. No timestamps, no ASK/BID text, no legend: **colour carries the side** (green = at/above ask, red = at/below bid, grey = between). **Newest on top**, scrollable. **Big prints (>= 2,000 sh, configurable) are highlighted strongly:** stronger tinted fill, 1px ring in the side colour, white 18px size text, taller row. Accessibility note: with labels removed, colour is the only signal; consider an optional setting to show text labels or use a colour-blind-safe pair.

**Bottom tabs**
- Orders: time, symbol, side, type (LMT / MKT / TRAIL STP), qty, price, status (Working amber, Filled green), Cancel on working orders.
- Open positions: symbol, side, qty, avg, last, unrealized $ and %, trail stop, "at stop" (profit locked or $ at risk), Flatten; totals row.

**Implementation notes**
- Proportional layout (fractions above); make pane boundaries resizable later. In `egui`, use custom panel allocation; scanner is a fixed-width left side panel.
- Scanner and tape lists need virtualised scrolling (`ScrollArea::show_rows`).
- Hidden-order detector, depth, imbalance, delta and position-banner logic as specified above; all pure functions with unit tests.

## Draggable order lines on the charts (agreed 2026-12-19)

User scenarios:
1. **Before placing an order:** place an order with stop and take profit attached, and carefully position each line first.
2. **With an open position:** adjust the stop and/or take profit afterwards.

Interactive prototype: artboard "Draggable lines prototype" (1200x720) in the same canvas; source `mockup/Draggable.dc.html` (its logic was smoke-tested in Node: sizing, guard rails, fill). The Workspace mockup now also shows a **take-profit (target) line** (green dashed, "Target 5.94") on the 1m, 5m and 10s charts, a TARGET column in Open positions, and a working take-profit order in Orders.

Behaviour spec
- **Draft state (arm a ticket):** three dashed lines appear: **entry (limit)**, **stop**, **take profit**. Nothing is sent until the user presses Buy. Shaded zones show risk (entry to stop, red tint) and reward (entry to target, green tint). Each line has a label chip with price and dollars (risk / reward) and reward:risk in R, and a **pill handle on the price axis**.
- **Share count** = floor(risk $ / (entry - stop)), recomputed live while dragging. Over the max position size (default 1,000 sh) the readout turns red and Buy is disabled with an explanation.
- **Buy** sends the entry plus stop plus take profit as one bracket: parent order first, then the two linked exit orders (OCA: when one fills the other cancels), only the last transmitted flag true. In the prototype the entry simulates an immediate fill.
- **Open position:** stop and take-profit lines are solid and draggable; the entry line is fixed at the fill price.
- **Modify on release:** re-send the order with the same IBKR order id and the new price. The line stays dashed with a "pending" chip until TWS confirms, then turns solid; on rejection, snap back and show the reason. Trailing stop: dragging changes the trail distance instead of a fixed price. A pending limit entry is draggable the same way.
- **Safeguards:** prices snap to the instrument's minimum tick (from contract details); long: stop must be below entry and target above (mirror for shorts); clamp to the visible range; only the axis pill starts a drag (not the line itself); optional **Lock lines**; keyboard: focus a pill and use Up/Down (Shift = 5 ticks); each key press is a modify; discard stale edits if the order fills or changes mid-drag (order state machine); risk-limit breaches shown in red; same lines on all four charts, kept in sync, drag on any.
- Prototype is long-only; add short mirror logic in the app.
- Cannot test the IBKR side here (bracket orders, modify, OCA behaviour): test on a paper account via the user's TWS. `rust-ibapi` supports placing and modifying orders; handle the order-status stream to drive the pending/confirmed states.

### CORRECTION 2026-12-20: the ticket lives IN the main charts (supersedes the "separate prototype" idea above)

The user did not want a separate window. Workflow, modelled on TWS:
1. **Press a hotkey** (B = buy ticket, S = sell ticket, Esc = cancel). Cursor becomes a crosshair on every chart.
2. **Click a price on any chart** (1m, 5m, 1D or 10s). That click becomes the entry.
3. **Three lines appear on that chart**: entry, stop, target (defaults: stop about 10 percent of the visible range away, min 0.08; target 2R). Each has the info box ("square") the user likes: `BUY 624 @ 5.73`, `STOP 5.65 · -$49.92`, `TARGET 5.89 · +$99.84 · 2.0R`, plus a price pill on the axis.
4. **Drag any line** (line, box or axis pill). Dragging the entry moves the whole bracket; **Shift** moves the entry alone (between stop and target). Share count = floor(risk $ / |entry - stop|), recomputed live; over the max size the box says "too large" and Confirm is disabled.
5. **The entry box has a Confirm button** (and an X to discard). Confirm sends the bracket (parent + stop + take profit as OCA, last child transmit=true).
6. **Open position:** its stop and target lines are always shown on every chart, solid, draggable the same way. On release re-send `placeOrder` with the same order id and new price; the line is dotted with "sending…" until TWS confirms.
Rules: long needs stop < entry < target (mirror for shorts); position stop/target stay on the correct side of last price; prices snap to min tick; keyboard Up/Down on a focused pill = 1 tick (Shift = 5).
Mockup: `Workspace.dc.html` implements this (arm buttons in the 10s header stand in for hotkeys because the canvas format has no global key handlers). Mockup limits: Orders and Positions tables and the depth banner stay static after Confirm. `Draggable.dc.html` is now only a logic reference; ask the user before deleting it.
Note: the live canvas index was edited by the user (extra pages, own artboard, Draggable moved). `mockup/canvas.json` here is stale; start from the live index.

## Caveats
- Cannot test IBKR connectivity here; the user must run those tests against TWS (paper account first).
- Simulated data only until a broker is connected. Not financial advice.

## Prototype status (2026-12-20)
Rust prototype exists in this folder (see README.md): layout, settings screen, TWS connection (read-only: account, balance, P&L). Verified: builds, 8 unit tests pass, renders under Xvfb (layout and settings screenshots checked), failed-connection path shows an error. NOT verified: a real TWS session. Next: market data (tick-by-tick, depth), real charts, the in-chart order ticket (see spec above), scanner.

### Update 2026-12-20 (later): live market data
Added: symbol feed (history for 10s/1m/5m/1D, tick-by-tick trades and quotes, smart depth), `Market` aggregator, `Book`, symbol box, data-type and extended-hours settings, `TRADEDECK_SIM=1` simulated feed. 13 unit tests pass; UI verified headless against the simulated feed only. NOT verified against TWS: historical request durations, tick-by-tick availability on paper, depth permissions. Scanner is still demo data. Next: verify with the user's TWS, hidden-order detector, delta chips, then the in-chart ticket.

### Update 2026-12-21: depth panel
Rebuilt to match the mockup (banner, imbalance bar, delta chips, boxed best bid/spread/ask strip, column headers, right-aligned 28px rows, tint per price level). Fixed: prices below $1 were shown with 2 decimals (so one price level looked like two tints); now 4 decimals. Missing exchanges (user's OMSW example: ARCA and NASDAQ in TWS, absent in the API depth stream): cause not confirmed, likely depth entitlements for the API session. Added `NBBO` synthetic row from the quote, `Depth feeds:` line and logging of TWS depth notices (2152) and gaps. Still to do: hidden-order (iceberg) detector, real position banner.

## Status: resizable layout
- Panels are mouse-resizable; sizes persist to `~/.config/tradedeck/layout.json` (`src/layout.rs`). Banner raised to 64px.
- The bottom panel uses a custom drag handle, because egui's remembered panel height was overwritten on the first frame.
- Real mouse dragging is untested headless; the save/restore round trip is verified.

## Status: live scanner
- `src/scan.rs` merges 5 scans (score by rank, weights in config); `broker.rs` has `scan_feed` and `scan_quote_feed`; the UI row click sends `SetSymbol`.
- Verified only against the simulated feed (`TRADEDECK_SIM=1`). Not yet tested against real TWS scans.
- Not done: enrichment (borrow, EDGAR, FINRA, halts feed), RVOL (needs average volume), intel tags.

## Status: bar cache, time axis, timeframe picker, type-to-change-ticker
- `src/cache.rs` (SQLite via rusqlite "bundled"), used by `history_feed` in `broker.rs`; `covered` table records how far back a complete download reached; only the gap since the newest cached bar is requested (`history_duration`, unit-tested).
- Tf now has 10s, 1m, 5m, 15m, 1h, 1D. The app sends `Command::SetTfs` so only on-screen timeframes are fetched.
- `src/timefmt.rs`: Eastern-time labels without a time-zone crate (DST rules for the US).
- Typing: `App::handle_typing`; letters typed over a chart build a ticker. Note for the order ticket: B/S/Esc hotkeys will have to coexist with this (idea: hotkeys only when the ticker box is empty, or use modifier keys).
- Verified with the simulated feed and fake X11 input; the cache itself is unit-tested but has not run against real TWS yet. Live trades are not written to the cache; they are re-downloaded as history next time.

## Decision: hotkeys
- Plain letters, digits, `.` and `-` over a chart always type a ticker (see `App::handle_typing`).
- Order-ticket and other hotkeys use **modifier combinations (Ctrl / Alt / Shift) and function keys** only, so they never clash with typing.
- When adding them, check `Event::Key { modifiers, .. }` (not `Event::Text`), and ignore them while a text box has focus (`ctx.egui_wants_keyboard_input()`).
- Open question: exact bindings (e.g. Ctrl+B / Ctrl+S to arm a buy / sell ticket, F-keys for size presets, Esc to cancel). Settle these when the in-chart ticket is built.

## Status: scanner look
- Scanner restyled after the mockup (header, chips, row highlight, pills) and is full height; bottom tabs sit under the charts only. Log moved to its own tab.
- RVOL is real: IBKR generic tick 165 gives average volume. Unit check needed: volume is now used as received (the earlier x100 was wrong); verify RVOL against TWS's Avg Volume column.
- Still missing from the mockup: SQZ, INTEL, FLOAT, MCAP (need the enrichment sources: EDGAR, FINRA short interest, borrow file, halts).

## Status: scanner enrichment (SQZ / INTEL / FLOAT / MCAP)
- `src/intel.rs` (pure, unit-tested): filing -> tag rules, squeeze score, row info, float.csv parser, FINRA settlement-date candidates.
- `src/enrich.rs`: threads for SEC (company_tickers.json, companyconcept dei/EntityCommonStockSharesOutstanding, submissions) and FINRA (POST api.finra.org EquityShortInterest, paged). Parsers are unit-tested on sample JSON written from the documented formats.
- **Not tested against the live services** (no network access in the build environment). First things to check on a real run: Log tab messages for SEC / FINRA errors; that FINRA's `offset` paging and `settlementDate` filter work as documented; that company_tickers.json loads.
- IBKR generic tick 236 (shortable shares) feeds SQZ; it is requested in the scanner quote feed.
- Not possible from free filings: FDA / CLIN / PR / UPLIST / RSPLIT tags; true free float.

## Status: SQZ reworked, PRICE back, MCAP in tooltip
- SQZ now = geometric mean of supply (short % float, days to cover, small float, scarce borrow) and demand (RVOL, day change, fresh catalyst filing), times 0.5 when an OFFER / DELIST / RESTATE / BANKRUPT tag is present (`intel::squeeze`, `SqzWeights`). Chosen after comparing in qualitative terms with what Scalpel's SQZ describes (tight supply, heavy demand, little new stock coming); no Scalpel numbers were used.
- Still not in: borrow fee (needs the IBKR borrow file), Reg SHO threshold list.
- Tune by comparing the top of the list with Scalpel on a real day (rank order, not values).

## Chart enhancement (done)
Pan/zoom, Level and Trend annotations (`src/chart.rs`, `annotations.json`), ticker badge on charts/depth/T&S, blue timeframe pill, NBBO row removed from depth, permanent resize bars and panel separator lines hidden. Untested: real-TWS behaviour. Next: in-chart order ticket, iceberg detector, position banner.

## Round 3
Symbol box removed from banner; amber ticker badge (centered via BADGE_DY in chart.rs); price-axis drag (ChartView.manual); scanner columns resizable (Layout.scan_cols, manual row layout in `scanner()`).

## Round 4
Scanner capped (scan_show, default 10, max 20), volume-per-minute term and dollar-volume gate in the ranking (`scan.rs`, `Tuning`), stickiness bonus. Watch 30, enrich 20. Next: VWAP (tick 233) only as a label for setups; setup chips; HOD break / gap and go from quotes.

## Round 5: bursts
`src/burst.rs` (detector, tested), Bursts panel, pool of 60 streamed symbols with per-symbol subscribe/unsubscribe and staggered starts, lag log. Next: micro-pullback label (needs 10 s bars from ticks), second scanner with strategy labels (EMA bounce, VWAP breakout, HOD break), optional sound. Sim feed now produces a burst every ~55 s (first at ~50 s).

## Round 6: order entry
`src/orders.rs` (plan(): marketable limit price, shares/$/fraction sizing, short and size limits; tested), broker `Command::Order / CancelOrders`, order update stream and positions feed, order panel under the depth (`order_entry` in app.rs), hotkeys F1-F5, Settings > Orders. Simulated broker fills orders instantly. NOT TESTED against real TWS: first run on the paper account with 1 share. Next: stops / take-profit and drag-able lines on charts, real Orders/Positions tabs, commissions.


## Round 7
Orders tab, Open positions tab and banner commissions are real (broker: OrderInfo and Commission events; app: OrderRow list, Account.commissions). Not tested against real TWS: commission reports and `executions()` at connect. Still missing: stop/take-profit orders.


## Round 8
Buttons show ask/bid. Chart bracket: `chart.rs` (`Draft`, `TradeUi`, `TradeEnv`, `draw_draft`), `broker.rs` (`Command::Bracket`, `place_bracket`: parent LMT + target LMT + stop STP LMT, children linked by parent id, last child transmits). Untested on real TWS: the bracket submission itself and whether children are accepted pre-market. Next: modify stop/target of an open position by dragging (needs order ids of the children kept per symbol, then `place_order` with the same id).


## Round 9
`keymap.rs` (KeyMap, Hotkey, resolve + tests), `orders::EntryKind`, `broker::BracketRequest` now generic (kind, optional target/stop; `place_bracket`), settings split into `page_*` functions in app.rs with `section`/`srow` helpers, hotkey flow in `handle_keymaps` / `complete_keymap` / `key_confirm_box`, chart price capture via `TradeUi.key_wait` and `ChartOut.price_click`. Untested on real TWS: STP, STP LMT and TRAIL parents, bracket children on non-limit parents.
