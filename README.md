# Alchimist (v0.6.8)

Clean-room multi-account trading & high-precision SarKhati desktop terminal built with **Rust**, **Tokio**, **SQLite**, and **Tauri v2** (React + TypeScript + Tailwind CSS v4, RTL Persian UI with Light/Dark themes).

## Workspace Structure

- `crates/cheetah-core`: Domain models, 22 Iranian broker definitions across 5 protocol families (`TadbirOnlinePlus`, `ExirRayan`, `MofidEasyTrader`, `AgahAsa`, `GenericRest`), commission/tax calculator, and AES-256-GCM credential encryption.
- `crates/cheetah-storage`: Local SQLite persistence with automatic schema migrations (`user_version` v0→v4) for encrypted accounts, per-account sessions, broker configs, profiles, active orders, order logs, and app settings (including custom NTP server).
- `crates/cheetah-brokers`: Async `BrokerAdapter` trait with direct in-app HTTP/OIDC PKCE + user-solved CAPTCHA/OTP flows (Mofid, Agah, Farabi, NahayatNegar, and Tadbir OnlinePlus), 5 protocol payload serializers, live buying power / active orders parsers, order edit/cancel, latency tester, and safe `Dry-Run` simulator.
- `crates/cheetah-marketdata`: TSETMC MarketWatch + per-symbol live quote/order-book fetcher (`GetMarketWatch`, `MarketWatchInit.aspx`, `GetClosingPriceInfo`, `GetInstrumentInfo`, `BestLimits`) with normalized Persian search.
- `crates/cheetah-scheduler`: RFC 4330/5905 NTP sync client (`pool.ntp.org:123` or custom server) and sub-millisecond staggered/burst order scheduler with warmup orders, volume stepping, and stop-on-accept rules.
- `apps/cheetah-desktop`: Tauri v2 desktop frontend + IPC backend with streamlined CheetahPlus-style direct login bar (and secondary WebView fallback in settings).

## Build & Test

```powershell
cargo test --workspace
cd apps\cheetah-desktop
npm.cmd install
npx.cmd tauri build --bundles nsis
```
