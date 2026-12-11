# AFK-only build

## Build targets

`cargo build --release --locked` and `cargo run --release --locked` select
`rapidbot-afk` by default. The executable is `target/release/rapidbot-afk.exe`;
debug builds use `target/debug/`. Close the running executable before rebuilding
it on Windows. Use the standard `target/` directory for builds.

The only executable target is `rapidbot-afk`. Authentication and protocol crates
are libraries; their standalone CLI and example targets have been removed.
`cargo check --workspace --all-targets --all-features --locked` checks every target.

## Windows window

Double-click `target/release/rapidbot-afk.exe` to open the native Windows window.
The sidebar lists previously added accounts. With no saved accounts, use
`+ 계정 추가` and complete Microsoft sign-in in the browser using the displayed code.
Select an account, enter its server host and port (default 25565), then click Run.
The button becomes Stop for that account. Select another account to run it at the
same time; stopping one account leaves the others connected. The last successfully
connected server host and port are saved separately for each Minecraft account
and restored when the window opens. Failed connections and unsubmitted edits do
not replace the saved server. Messages are kept separately while the window is open.

Click `전체 실행` beside Add Account to connect all idle accounts to their own
last successfully connected server. Unsaved field edits are not used. Accounts
already running/connecting/stopping and accounts without a saved server are
skipped. A corrupt server record is reported for that account without preventing
the remaining accounts from starting. The existing connection spacing also
applies to this bulk action; each account can still be stopped individually.

The sidebar shows each account name and a status dot: green for connected/active,
red for an error, and gray for inactive, connecting, or stopping. Text distinguishes
these transitional states. Select an error account to read its error and retry.
Closing the window cancels all authentication and disconnects all sessions.

Selecting an account shows `서버 누적 접속시간` for its server address. Within this
GUI process, a server's clock runs while at least one account is connected and
loaded; overlapping accounts count only once. Authentication and reconnect waits
are excluded. Host names are case-insensitive and ports distinguish servers.
Server transfers remain attributed to the configured server, excluding transfer
connection waits. Editing the address switches the displayed server total.
Totals survive account deletion and program restarts in
`%LOCALAPPDATA%/RapidbotAfk/accounts/server-uptime.json`. They are saved on connection
status changes, disconnect, normal window close, and every 30 seconds while active.
A forced process termination can lose time since the last save; time while the
program is closed is never counted. The display updates once per second.
This ledger covers the accounts in one GUI instance, not separate EXEs or CLI sessions.

Connections to the same resolved server address are spaced at least five seconds
apart across accounts in this process. If login is rejected with `Connection
throttled`, the account waits 10 seconds, then 20 seconds for up to two retries.
The sidebar shows the waiting state and Stop cancels it. Other initial login errors
are not retried. After the player has loaded, a disconnect starts automatic
reconnection: wait 60 seconds before each attempt, stop after 60 consecutive failed
attempts, and reset the counter when the player loads successfully again. Each
reconnect performs one login attempt, including when the server throttles it.
Packet reception times out after 90 seconds without a complete packet. Stop,
closing the window, or Ctrl+C cancels both connections and pending retries.
Separate running EXEs do not share this connection queue.

The GUI stores accounts under `%LOCALAPPDATA%/RapidbotAfk/accounts`, using the
existing encrypted account store and Windows credential storage for its encryption
key. Existing `main` accounts remain available. Starting an account reuses/refreshes
its saved authentication when possible. Adding an account opens a fresh login;
the same Minecraft identity cannot be added twice. No
password is entered into the AFK window. Authentication and networking run off the
UI thread. The native message loop sleeps when idle; no graphical frame loop or
webview is added. Actual Microsoft sign-in requires user interaction.

## Command-line mode

Passing arguments keeps the existing token-based command-line mode below.

Build the AFK executable:

```powershell
cargo build --release -p rapidbot-afk
powershell -NoProfile -File tools/start-afk.ps1 -Server play.example.net
```

The helper prompts for a **Minecraft Services access token** without displaying it,
then pipes it to `target/release/rapidbot-afk.exe`. The token is not saved or passed
as a process argument. Microsoft OAuth/Xbox tokens are not interchangeable with it.
Authentication fetches the account profile and chat certificate, then uses Mojang
session join and the server's encryption handshake. In command-line mode no device-code login or token
refresh is started by the AFK executable. Supply a fresh token if authentication fails.

For integration with a token provider, pipe one token line into:

```text
rapidbot-afk.exe host:port --token-stdin
```

Do not type a literal token into shell history. Ctrl+C closes the connection.
If a server supplies a code of conduct, the client prints it and stops. After reading
it, pass `-AcceptCodeOfConduct` to the helper (`--accept-code-of-conduct` to the exe).

## Runtime and compatibility

- Pinned to this repository's Minecraft 26.3 / protocol 777 packet definitions.
- The GUI shares one async worker across account tasks, with independent cancellation.
  The CLI uses a current-thread runtime. Both wait for network traffic. No frame loop, 20Hz
  simulation, rendering, audio, physics, pathfinding or input modelling.
- Depends only on auth, connect, protocol and wire codecs.
- Replies to login/configuration exchanges, KeepAlive, Ping, position/rotation
  corrections, chunk batches, cookie requests and resource-pack prompts. Supports
  configuration re-entry and up to eight server transfers. Cookies are bounded.
- Keeps only position/rotation, loading flags and small chat receipt state. Chunk,
  entity and registry payloads are consumed without creating gameplay objects.
  AFK reception decodes only the ID of discarded compressed packets, then skips
  their remaining compressed bytes. Their payload length/checksum is intentionally
  not validated; required payloads are fully decoded and validated. Framing, declared
  size limits, packet IDs, bundle counts and the continuous TCP cipher remain active.
  Receive buffers are 16 KiB, required bodies are reused, and buffers above 256 KiB
  are trimmed when consumed/reused. No full-body allocation is made for discarded packets.
- View distance is requested as 2 and chat is commands-only. The server controls actual traffic.
- Required resource packs are refused; such servers cannot be joined by this build.
- Sends `/afk` once per connection
  (leave, then accept). No automatic movement, death respawn, anti-AFK bypass
  or ordinary chat sending. Server idle limits and anti-cheat can still disconnect this client.
  Mount/vehicle simulation and full signed-chat validation are outside this build.
- Chat certificate is announced at play login; automatic certificate/token renewal
  is not implemented. Long sessions on servers requiring renewal need further work.
- Loading is acknowledged after the initial position correction,
  without waiting for rendering. No fake chunk world is built.

## Validation

```powershell
cargo test -p rapidbot-afk -p rapidbot-connect -p rapidbot-auth --lib
cargo test --workspace
cargo tree -p rapidbot-afk
```

Local tests cover compressed login, configuration, KeepAlive/Ping, teleport replies,
loading-once, chunk discard/batch response, configuration re-entry, cookies/transfers,
invalid IDs and required packet decoding. Auth tests use local HTTP services rather
than real credentials. These do not prove live online-server compatibility or
measured resource savings; verify both with an actual account and target server.
