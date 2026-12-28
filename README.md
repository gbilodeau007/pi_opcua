# PI_OPCUA

An OPC UA **server** (a simulated PLC) and an OPC UA **client** written in Rust,
for testing communications with PLCs. It is also the OPC UA base for
[RhubarbPi Studio](https://github.com/gbilodeau007/rhubarbpi-studio).

Built on [async-opcua](https://crates.io/crates/async-opcua) 0.20.

## Download

Ready-built programs are on the [releases page](https://github.com/gbilodeau007/pi_opcua/releases/latest):

| File | For |
|---|---|
| `pi_opcua-v0.2.1-linux-x86_64.tar.gz` | Linux PC, 64-bit (static, any distribution) |
| `pi_opcua-v0.2.1-raspberrypi-aarch64.tar.gz` | Raspberry Pi with 64-bit Raspberry Pi OS (Pi 3/4/5) |
| `pi_opcua-v0.2.1-raspberrypi-armv7.tar.gz` | Raspberry Pi with 32-bit Raspberry Pi OS |
| `pi_opcua-v0.2.1-windows-x86_64.zip` | Windows 10/11, 64-bit |

Each archive holds `pi_opcua_server`, `pi_opcua_client`, an example
`pi_opcua_server.toml`, this README and the license. Unpack it and run the
programs from a terminal; there is nothing to install. On Linux / Raspberry Pi:

```bash
tar xzf pi_opcua-v0.2.1-raspberrypi-aarch64.tar.gz
cd pi_opcua-v0.2.1-raspberrypi-aarch64
./pi_opcua_server -c pi_opcua_server.toml
```

On Windows, allow the server through the firewall when asked (port 4840), and
run `pi_opcua_client.exe` from Command Prompt or PowerShell.

## Build

```bash
cargo build --release
```

This gives two programs in `target/release/`:

| Program | What it does |
|---|---|
| `pi_opcua_server` | A simulated PLC: tags in folders, simulated values, writable commands |
| `pi_opcua_client` | Connects to any OPC UA server or PLC: browse, read, write, monitor, poll, automatic test |

## Server

```bash
pi_opcua_server                          # built-in demo tags, port 4840
pi_opcua_server -p 4841 --host 127.0.0.1 # other port / only local
pi_opcua_server --write-config my_plc.toml   # copy the demo config to edit
pi_opcua_server -c my_plc.toml           # run your own tag table
pi_opcua_server -c my_plc.toml --list    # print the tag table and exit
```

On start it prints the endpoint URL, the namespace index and every tag's NodeId.

- **Tags** are grouped in folders under `Objects/<plc_name>/`. Each tag's
  NodeId is `ns=<n>;s=<Folder>.<Tag>` (the namespace is usually `ns=2`).
- **PLC types**: Bool, Byte, Word, DWord, LWord, SInt, Int, DInt, LInt, USInt,
  UInt, UDInt, ULInt, Real, LReal, String. They map to OPC UA Boolean, Byte,
  UInt16, UInt32, UInt64, SByte, Int16, Int32, Int64, ..., Float, Double,
  String. Writes of the wrong type are refused (`BadTypeMismatch`), like a
  real PLC.
- **Simulation** (`sim = { kind = ... }`): `counter`, `toggle`, `sine`, `ramp`,
  `square`, `clock`, and `mirror`, which follows another tag after a delay
  (e.g. `Status.Motor_Running` follows `Commands.Motor_Start` after 500 ms), so
  you can test a command → feedback loop.
- Simulated tags are read-only unless `writable = true`; other tags are
  writable unless `writable = false`. Client writes are logged.
- `_Diagnostics` holds CycleCount, Uptime_s, CycleTime_ms and Version.
- **Security**: endpoints None, Sign and SignAndEncrypt with Basic256Sha256,
  Aes128Sha256RsaOaep and Aes256Sha256RsaPss. Anonymous login and user/password
  logins (`[[security.user]]`, demo: `operator` / `plc123`). A self-signed
  certificate is created in `pki-server/` on first start. It lists the
  machine's name and all its IP addresses, and is re-created when they change
  (add other names with `cert_hostnames`), so clients that check host names
  accept it when connecting by IP. By default any client
  certificate is accepted (`trust_client_certs = true`); set it to `false` and
  move certificates from `pki-server/rejected/` to
  `pki-server/trusted/` to control who may connect.

See [src/default_server.toml](src/default_server.toml) for the full,
commented configuration.

## Client

```bash
pi_opcua_client -u opc.tcp://192.168.0.10:4840 endpoints
pi_opcua_client -u opc.tcp://192.168.0.10:4840 namespaces
pi_opcua_client browse objects -d 4 --values
pi_opcua_client read Simulation.Counter Commands.Mode
pi_opcua_client write Commands.Motor_Start TRUE
pi_opcua_client write Types.T_Word 16#BEEF
pi_opcua_client write 'ns=3;s="DB1"."Setpoint"' 12.5
pi_opcua_client monitor Simulation.Sine Status.Motor_Running -i 100
pi_opcua_client poll Simulation.Counter -i 500 -c 20
pi_opcua_client test                 # read-only communication test
pi_opcua_client test --write         # also write, read back and restore
```

Options valid for every command:

| Option | Meaning |
|---|---|
| `-u, --url` | Server URL (default `opc.tcp://localhost:4840/`, or `PI_OPCUA_URL`) |
| `-s, --security` | `none`, `sign` or `encrypt` |
| `--policy` | e.g. `Basic256Sha256` (default: the strongest the server offers) |
| `--user`, `--password` | User login (or `PI_OPCUA_PASSWORD`; asked for if missing) |
| `--ns` | Namespace for short ids like `Folder.Tag` (default 2) |
| `--strict-certs` | Full certificate checks: only trust server certificates in `pki-client/trusted/`, and check host name, application URI and dates. Default: trust any server certificate and skip those checks (PLC certificates often do not list the IP you use) |
| `--timeout-ms` | Connect and request timeout (default 5000) |
| `-v` | More logging |

**Node ids** can be the full OPC UA form (`ns=3;s="DB1"."Speed"`,
`ns=2;i=1001`, `i=85`), a short `Folder.Tag` (string id in `--ns`), or
`objects` / `root` / `server`.

**Values** are typed as PLC literals: `TRUE`/`FALSE`/`1`/`0`, `42`, `-7`,
`16#FF`, `2#1010`, `3.5`, text. The type is read from the variable, or given
with `--type DInt`.

The client always connects to the URL you typed, even if the server advertises
another host name in its endpoints (common with PLCs behind NAT or with
`0.0.0.0`).

**Lost connections:** when the server stops or no longer answers, `monitor` and
`poll` print `CONNECTION LOST`, try again every 2 seconds, and carry on after
`CONNECTED AGAIN`. At the end they print how often and how long the connection
was lost. These messages go to stderr, the values to stdout. With
`poll -c`, reads missed meanwhile count too, so it ends in time. The exit code
is 1 if there is still no connection at the end. A connection that fails
at the start is an error at once.

### `test`

1. Connect (prints the security used and the connect time) and read the namespace table.
2. Browse from Objects (or a given node) and collect every variable.
3. Read all values, data types and access levels; report bad statuses.
4. Latency: N single reads (min / avg / p95 / max).
5. Subscribe to up to 200 variables and count notifications.
6. With `--write`: for each writable variable, write a changed value, read it
   back (for up to 1 s, since a PLC may take a write at its next scan), and
   restore the original. **Do not use `--write` on a PLC that runs a machine.**

The exit code is 0 when everything passed, 1 otherwise, so it can be used in scripts.

## Testing against a real PLC

- **Siemens S7-1500 / S7-1200 (fw ≥ 4.4)**: turn on the OPC UA server in the
  CPU properties, and make tags visible ("Accessible from HMI/OPC UA").
  Tags appear as `ns=3;s="DataBlock"."Tag"`. Run
  `pi_opcua_client -u opc.tcp://<plc-ip>:4840 test` first; if the PLC only
  allows secure endpoints, add `-s encrypt` and trust the client certificate
  (`pki-client/own/cert.der`) in TIA Portal / the PLC's certificate manager.
- **Codesys**, **Beckhoff TwinCAT**, **B&R**, **Rockwell (with OPC UA)**: the
  same commands work; use `endpoints` and `browse` to find the namespace and
  node ids.

## Using it as a library

The crate `pi_opcua` exposes the parts the programs are built from, for
RhubarbPi Studio and other tools:

- `pi_opcua::plc_types::PlcType`: PLC types, OPC UA mapping, literal parsing.
- `pi_opcua::config::ServerConfig`: the server's TOML configuration.
- `pi_opcua::server::PlcServer`: build and run the server.
- `pi_opcua::provider::TagServer`: the server showing a real program's tags
  instead of simulated ones. The program publishes its values with
  `set_values` and takes the values clients wrote with `take_writes`, between
  two of its cycles; `set_accepting(false)` refuses writes (BadOutOfService),
  e.g. while the PLC is in STOP. RhubarbPi Studio's `TPO_OPCUA` runs on it.
- `pi_opcua::client::Connection`: connect, browse, read, write.

## License

MIT
