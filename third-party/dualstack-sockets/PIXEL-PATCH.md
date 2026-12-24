# Pixel patch

Vendored copy of `librqbit-dualstack-sockets` 0.7.0 (Apache-2.0), wired in via
`[patch.crates-io]` in `app/Cargo.toml`.

Changed: `src/bind_device.rs` and `Cargo.toml` (Windows-only `windows-sys`
dependency, empty `[workspace]` table).

Why: upstream returns `Error::BindDeviceNotSupported` for `BindDevice` on
Windows. This copy resolves a friendly adapter name (e.g. "ProtonVPN") or
AdapterName GUID via `GetAdaptersAddresses` and applies `IP_UNICAST_IF` /
`IPV6_UNICAST_IF` to the socket. This steers outgoing traffic (TCP connect,
UDP send) and fails closed if the adapter is down. Non-Windows code is
unchanged.
