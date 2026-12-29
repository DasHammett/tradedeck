# Tradedeck (prototype)

Linux-native day-trading cockpit for Interactive Brokers. Rust + egui, **X11 only** (no Wayland code is compiled in), OpenGL rendering.

## What works in this prototype
Layout, settings screen, and **live data from TWS** for one symbol at a time. Read-only: this build places no orders.

| Panel | Source |
|---|---|
| Banner: balance, P&L (day / realized / unrealized) | TWS account data (live) |
| 1m, 5m, 1D, 10s charts | History from TWS (1 day of 1m, 3 days of 5m, 1 hour of 10s, 3 months of daily), then the last candle follows every trade (tick-by-tick) and new candles open on time |
| Market depth | TWS "smart depth": up to 10 rows a side, each row tagged with its exchange, same price = same tint; position banner (empty for now), imbalance bar over the top 5 levels, 10s / 1m / 5m buy-minus-sell delta, best bid x size / spread / best ask x size. Prices below $1 show 4 decimals. If the quote (NBBO) shows size that no depth row explains, an `NBBO` row is added at the top (see below) |
| Time and sales | Tick-by-tick trades, newest on top; green = at or above the ask, red = at or below the bid, grey = in between (judged against the live quote); prints of 2,000 shares or more are highlighted |
| Scanner | **Live** from IBKR market scanners (see below) |
| Orders / Open positions | Empty (read-only build) |
| Commissions | Not shown yet |

Change symbol: type it in the SYMBOL box in the banner and press Enter (or set the default in Settings). Panels are labelled "demo data" when not connected, "SYMBOL · live" when connected.

What TWS needs to deliver this
- A **market data subscription** that covers the symbol. For a paper account this means turning on, in Client Portal (Settings > Paper Trading Account), the option to share the live account's market data with the paper account.
- Market depth by exchange needs the **Level 2 / depth subscriptions** for those exchanges (e.g. NASDAQ TotalView, NYSE OpenBook). Without them the depth panel stays empty and the log says why.
- Tick-by-tick data is real-time only; TWS may refuse it when you pick "Delayed" in Settings. The charts still load their history, but they will not tick, and the log shows the refusal. IBKR also limits tick-by-tick and depth requests (a few at once), so this prototype follows one symbol.
- Outside market hours (nights, weekends) there are no new ticks. History still loads. Choose "Frozen" in Settings to see last-close values.

**Depth rows from exchanges without a depth feed.** TWS's own depth window can show rows (e.g. ARCA, NASDAQ) that the API depth stream does not deliver; which exchanges arrive depends on the depth subscriptions the API session is entitled to. The panel prints `Depth feeds: ...` under the rows (the exchanges actually seen), and the log shows TWS's own notice (code 2152) naming the exchanges. When the quote's best bid/ask has size that none of those rows account for, the panel adds a dimmed, outlined `NBBO` row at that price with the unexplained size. Its exchange is unknown. Compare `Depth feeds` with the exchanges in TWS's window to see what is missing.

Try the layout without TWS or while the market is closed: start with `TRADEDECK_SIM=1 tradedeck`. Symbol `OMSW` in simulation mimics a sub-dollar stock whose best prices come from exchanges without depth. This replaces TWS with a random simulated feed that produces the same events (clearly labelled "SIMULATED" in the log). It is only for judging how the panels behave.

Known limit: no system clipboard (copy/paste to other programs). That feature drags Wayland code in, so it is switched off for now.

## Dependencies (Gentoo)

Build time
- `dev-lang/rust` (or `dev-lang/rust-bin`), **version 1.95 or newer** (`rustc --version`; the dependencies require it)
- a C toolchain: `sys-devel/gcc` and `sys-devel/binutils` are already in `@system`
- network access during the build (cargo downloads the crates from crates.io)

Runtime (the app loads these when it starts; they are not linked at build time, so a missing one shows up as a start-up error naming the library)
- `x11-libs/libX11`, `x11-libs/libXcursor`, `x11-libs/libXi`, `x11-libs/libXrandr`, `x11-libs/libxcb`
- `x11-libs/libxkbcommon` built with the `X` USE flag
- OpenGL: `media-libs/mesa` (or the NVIDIA driver) providing `libGL` / `libEGL`

```
emerge --ask --noreplace dev-lang/rust x11-libs/libX11 x11-libs/libXcursor x11-libs/libXi x11-libs/libXrandr x11-libs/libxcb x11-libs/libxkbcommon media-libs/mesa
```
If emerge asks for a USE change on libxkbcommon, accept `x11-libs/libxkbcommon X`.

## Build and run
```
cargo build --release
./target/release/tradedeck
```

## Install
Per user (no root), installs to `~/.cargo/bin/tradedeck`:
```
cargo install --path .
```
Make sure `~/.cargo/bin` is in your `PATH` (add `export PATH="$HOME/.cargo/bin:$PATH"` to `~/.bashrc` or `~/.zshrc`). Uninstall with `cargo uninstall tradedeck`.

System-wide, installs to `/usr/local/bin/tradedeck` (as root, after `cargo build --release`):
```
install -Dm755 target/release/tradedeck /usr/local/bin/tradedeck
```
`./install.sh` does the per-user install and also adds a menu entry (`~/.local/share/applications/tradedeck.desktop`).

The settings file lives in `~/.config/tradedeck/config.json` in either case.

## The font
Kibernetyk Mono is **embedded in the executable** (`include_bytes!` in `src/theme.rs`). Nothing needs to be installed on the system and the app never looks for the font on disk. If you want to swap the font, replace `assets/fonts/KibernetykMono-Regular.ttf` and rebuild. Licence: SIL OFL 1.1 (`assets/fonts/OFL-NOTICE.txt`).

## Connect to TWS paper trading
1. In TWS (paper login): Edit > Global Configuration > API > Settings: tick "Enable ActiveX and Socket Clients". Port 7497 is the paper default.
2. If TWS runs on another machine, add this machine to "Trusted IPs" and untick "Allow connections from localhost only".
3. Start Tradedeck, pick the "TWS paper" preset, Save and connect.
With "Paper only" ticked (default) the app refuses any port other than 7497 / 4002.

The market data side has not been tested against a live TWS session (this build was only run against the simulated feed). Expect to report adjustments after your first run. Errors appear in the banner (hover the status text) and in the connection log on the Settings screen.

## Code layout
- `src/config.rs` settings, load/save, paper guard (unit-tested)
- `src/broker.rs` TWS worker threads (account, history, ticks, depth), `BrokerEvent`s, and the simulated feed
- `src/market.rs` live state: candles per timeframe built from trades, tape, quote (unit-tested)
- `src/book.rs` order book from depth updates, imbalance (unit-tested)
- `src/app.rs` window layout and settings screen
- `src/theme.rs` colours and the font
- `src/demo.rs` fictional data
- `src/model.rs` candle / position types (unit-tested)
- `HANDOFF.md` product notes, boundaries and the full feature plan

## Resizing panels

The workspace is dockable (egui_dock). Every panel is a tab: Scanner, Charts A to D, Depth, Order, Time & sales, Orders & positions. Drag a panel's tab onto the edge of another panel to put it beside, above or below it, onto the middle of a panel to stack it as tabs, and drag the gaps between panels to resize them. The **Layout** menu in the top bar switches between saved arrangements, saves the current one under a name, resets it to the built-in arrangement, or deletes it; edits are saved into the arrangement in use as soon as you release the mouse. Arrangements live in `~/.config/tradedeck/dock-layouts.json`. Chart A is the egui-charts 1-minute chart; each chart's timeframe is picked in its own header. Settings > Interface > **Reset panel sizes** resets the arrangement in use. Scanner column widths are still saved in `layout.json`.

## Scanner

Five IBKR scans run on US stocks (`STK.US.MAJOR`), each limited to your price range (Settings, default $0.50 to $50, 25 rows):
`TOP_PERC_GAIN` (GAIN), `SCAN_stVolumeVsAvg3min_DESC` (VOL3), `HOT_BY_VOLUME` (HOT), `HIGH_OPEN_GAP` (GAP) and `HALTED` (HALT).
They are merged into one row per symbol. A scan's rank r of n rows scores `weight * (1 - (r-1)/n)`, summed over the scans the symbol appears in; the weights are in Settings (`scan_weights` in `config.json`). The SCANS column shows which scans list it.
IBKR scans return only rank and contract, so price, change vs previous close and volume come from live quotes for the top 15 merged symbols (rows below that show "-"). Click a symbol to load it into the charts, depth and tape.
Scans need a market data subscription and usually return nothing outside pre-market and regular hours. IBKR allows about 10 scanner subscriptions at once; Tradedeck uses 5. Scan codes are unverified against `reqScannerParameters`; failures are logged in the connection log.

## Charts

- **Time axis:** intraday charts show US Eastern (exchange) time, with the date at day changes; daily charts show dates.
- **Timeframe:** click the timeframe name at the top left of a chart (1m, 5m, ...) and pick 10s, 1m, 5m, 15m, 1h or 1D. The choice per chart is saved in `layout.json`. Only the timeframes on screen are downloaded.
- **Change ticker by typing:** move the mouse over any chart and type the symbol (a box appears in the chart), Enter loads it, Esc or Backspace edits/cancels. It does nothing while a text box has focus. No click is needed.

## Bar cache

Downloaded history is stored in a SQLite database, `~/.local/share/tradedeck/bars.db` (it is created automatically; delete it to start fresh). When you return to a symbol the cached bars are shown at once and only the missing recent part is requested from TWS. A series is stored per symbol, timeframe and regular/extended-hours setting, and kept up to three times the download window. The SQLite library is compiled into the binary (no extra Gentoo package needed beyond the C compiler Rust already requires).

## Scanner panel

The scanner is a full-height column on the left. The header shows the number of merged stocks and the Eastern-time clock; **Filters** opens Settings (price range, rows, score weights). The five chips are the scans: the dot is green when a scan returned rows (amber for halted, grey for none), and clicking a chip includes or excludes that scan from the merged list. Columns: PRICE, CHG% (vs previous close), RVOL (today's volume / IBKR average volume, amber from 5x), SQZ, INTEL and FLOAT (see below). Hover a symbol for volume, scans, market cap and short data.

## Log tab

Connection and feed messages are in the **Log** tab next to Orders and Open positions (time in Eastern, larger font, problems in amber). The last 500 messages are kept.

## Scanner columns: SQZ, INTEL, FLOAT

IBKR does not provide these, so they come from public sources, downloaded in the background (separate from the TWS connection) for the top 40 scanner rows:

| Column | Source | Notes |
|---|---|---|
| FLOAT | same shares outstanding, shown with `~` | Free float is not in any free feed, so this is an upper bound. To use real floats, create `~/.config/tradedeck/float.csv` with lines like `ABCD,18.4M` (K/M/B suffixes, `#` comments); those values are shown without the `~`. |
| INTEL | SEC EDGAR filing list | OFFER (prospectus / S-1 / S-3 / private placement), EARN (8-K 2.02), DEAL (1.01, 2.01), DELIST (3.01), RESTATE, BANKRUPT, MGMT, CHARTER (5.03, often a reverse split), 8-K (7.01 / 8.01), MERGER, 13D. Each tag has its own time window (3 days for an 8-K, 30 days for an offering). HALT comes from the halted scan. Tags such as FDA, CLIN or PR need press-release text and are not available from filings. |
| SQZ | my own 0-100 heuristic | A squeeze needs tight **supply** and real **demand** at once, so the two sides are combined as a geometric mean (if either is near zero the score is near zero), and fresh dilution halves it. Supply: FINRA short interest as % of float (30% = full), days to cover (10 = full), small float (1M shares = full, 100M = zero), few shares left to borrow at IBKR (<1M = scarce). Demand: RVOL (10x = full), day change (+50% = full), a catalyst filing in the last 4 days (EARN, DEAL, MERGER, 13D, MGMT, 8-K). Dilution: an OFFER, DELIST, RESTATE or BANKRUPT tag. Unknown inputs are left out; no supply data or no demand data means no score. All weights are under `sqz` in `config.json`. A screen, not a prediction. |

Short interest is FINRA's twice-monthly report (published about 7 business days after the settlement date), so it can be two to four weeks old. Short interest data: FINRA.

**Setup:** the SEC requires requests to identify you. Enter your e-mail in Settings ("SEC contact e-mail"); without it the SEC columns stay empty and the Log tab says so. Requests are paced well under the SEC limit of 10 per second. Downloads are cached in `~/.cache/tradedeck/` (`sec-cache.json`, `company_tickers.json`, `short-interest.json`). Turn it all off with the checkbox in Settings.

## Charts: pan, zoom, annotations

- Drag with the mouse to pan, mouse wheel to zoom (anchored at the cursor), double-click to reset the view.
- Annotations (saved per ticker in `~/.config/tradedeck/annotations.json`): **Level** (horizontal line, 1 click) and **Trend** (trend line, 2 clicks) buttons in each chart header, or Ctrl+H / Ctrl+T. Right-click a line to delete it, Ctrl+Delete clears the ticker, Esc cancels the active tool.
- Typing letters/digits over a chart still changes the ticker; hotkeys are Ctrl+key or function keys only.

- Price axis: drag the right-hand price scale up/down to stretch or squeeze the price range (autoscale turns off, an "auto" chip appears). With manual scale on, dragging the chart vertically also moves the price range. Double-click the axis or click "auto" to go back to autoscale.
- Scanner columns: drag the edge between column titles to resize; widths are saved in `layout.json`.

## Scanner list size and ranking

The five IBKR scans are merged as before, then:
- the best 30 candidates get live quotes (these are the only ones that use market-data lines);
- **volume per minute** (last 90 s, from the volume ticks) is added to the score, relative to the stock's normal per-minute volume;
- rows whose dollar volume per minute is below a minimum are hidden (they stay hidden only once a rate is known, so new rows are not dropped during their first ~20 s);
- rows already on the list get a small bonus so the list does not flicker;
- only the top N (default 10, max 20) are shown.

Settings > "Scanner list": rows shown, volume/min weight, minimum dollars per minute. Hover a row to see its volume per minute.

## Bursts

A detector watches the live price and volume of every streamed scanner symbol (the "pool", default 60) and lists a stock in the **BURSTS** panel (top of the left column) the moment it moves much faster than usual: at least `move %` in the last 60 s, at least `x typical` times its own usual 60 s move, volume of at least `volume x` its normal per-minute volume, and minimum shares and dollars so a single print cannot trigger it. Defaults: 1.5 %, 2.5x, 3x, 3,000 shares, $5,000, price $1 to $20, float under 20 million. A symbol cannot fire again for 90 s. All values are in Settings > Bursts.

Each burst is written to the Log tab with the numbers behind it and how long the stock had been on a scan list ("not on any scan list" means the detector found it before IBKR's scans did). The Log also records `SCAN <symbol> first listed in <scan>` the first time a symbol shows up in a scan, so you can compare the two after a session. Click a burst row to load the symbol.

Notes: the pool uses one market-data line per symbol (60 by default, plus the chart symbol's lines); check your account's limit in TWS (Account > Management). `rows per scan` now defaults to 50 (IBKR's maximum); an existing config.json keeps its old value until you change it in Settings.

## Order entry

Under the market depth. **Off by default**: tick Settings > Orders > "enable order entry". Use the paper account first; with "Paper only" on, the program refuses any port except 7497 / 4002.

- Size in **Shares** or **$ amount** (a dollar amount becomes whole shares at the order's price); `1k` and `2.5k` work in the box.
- **BUY** goes to the ask plus a price buffer (default $0.02, never more than 2 % of the price); **SELL** goes to the bid minus the buffer. These are limit orders ("marketable limits"): they fill like market orders unless the price runs away, they are accepted pre-market (IBKR does not take market orders there), and they cannot fill at a crazy price. Orders are sent for extended hours too.
- **Sell half**, **Sell all** (the real position from TWS), **Cancel orders** (this client's open orders in the symbol).
- **Passive**: buy at the bid / sell at the ask instead of crossing the spread. **IOC**: whatever does not fill at once is cancelled. **Confirm**: ask before sending (always on on a non-paper port).
- Safety: a sell cannot be larger than the position (no accidental short, unless "allow short selling" is ticked), max shares and max dollars per order (defaults 5,000 shares, $10,000), orders on a non-paper port always ask first.
- Hotkeys: all of them are keymaps (Settings > Keymaps), including the defaults F1 buy, F2 sell, F3 sell half, F4 sell all, F5 cancel orders, Ctrl+B / Ctrl+Shift+S chart bracket. Edit or delete them freely; "Restore built-in keys" adds missing ones back. With Confirm on, Enter sends and Esc cancels.
- The position banner above the depth now shows the real position and its unrealised P&L. Order status and errors from TWS go to the Log tab (lines starting with `ORDER`).

Not built yet: stop and take-profit orders, dragging order lines on the charts, an Orders / Positions tab filled with real data.


### Round 7: orders, positions, commissions

The Orders tab lists today's orders (newest first, with a Cancel button on working ones), the Open positions tab lists positions with last price and P&L (Sell all works for the symbol on the charts), and the banner shows the commissions and fees of today's executions (read from TWS commission reports, counted once per execution, and loaded for earlier executions at connect). STOP/TARGET stays empty until stop orders exist.


### Round 8: ask on the button, chart brackets

- The BUY and SELL buttons show the plain ask and bid. The order is still a limit at the ask plus (or bid minus) the buffer, which is set in the order panel ("buffer $") and in Settings, and shown in the confirmation line.
- Chart trading: the Ctrl+B / Ctrl+Shift+S keymaps, the Buy / Sell buttons (in the header of the 5m / 1D / 10s charts, in the top toolbar of the 1-minute egui-charts chart), or right-click > Buy / Sell bracket here on the 1-minute chart. The 1-minute chart's Cancel button discards a pending bracket, or cancels the symbol's working orders when nothing is pending. Click a price on any chart: the entry (blue), stop (orange) and target (green) lines appear. Drag any line; dragging the entry moves the whole bracket, Shift+drag moves the entry alone. The box at the entry shows the shares (risk per bracket divided by the stop distance, within the size limits), the dollars at risk and the R multiple. **Confirm** sends the entry with the stop and target attached; Esc or x discards.
- The stop is a stop-limit (market stops are not accepted outside regular hours); its limit is "stop slack $" beyond the stop (Settings).
- Not built yet: dragging the stop and target of an open position to modify the live orders.


### Round 9: settings overhaul and keymaps

- Settings is now a category list (Connection, Market data, Scanner, Bursts, Orders, Keymaps, Interface) with grouped sections, a short explanation under each setting, and a footer with Save and connect / Save / Back (Back discards; "Unsaved changes" shows when something differs).
- **Keymaps**: each one has a name, a recorded key (click Record key, press the combination; plain letters are refused because they type a ticker), side, type (LMT, STP, STP LMT, TRAIL), offset in cents (the trailing amount for TRAIL), price source (Bid, Ask, or Chart: press the key, then click a price on any chart) and an optional bracket (price base Bid/Ask/Chart, take profit and stop loss in cents from that base; 0 leaves a leg out). Offsets go above the price for a buy and below it for a sell. Size comes from the order panel (shares or $). Confirmation follows the "confirm each order" setting; a box at the bottom shows exactly what will be sent.
- STP and TRAIL are only triggered by IBKR in regular hours; use STP LMT pre-market. A bracket's stop is always a stop-limit (stop slack in Orders).

## Fonts

Settings > Interface > Fonts: pick the data font (numbers, tables, depth, tape) and the interface font from the fonts installed on the computer, or type the path of any `.ttf` / `.otf` file, and set a size for each (14 pt is the built-in size). Changes apply at once and are saved in `config.json`. Text is centred by measuring each font file (ascent, descent, line gap and capital height), so any font sits in the middle of buttons, rows and chips; the built-in font measures the same as the hand-tuned value it replaced. The egui-charts chart draws its own axis text in the interface font.
