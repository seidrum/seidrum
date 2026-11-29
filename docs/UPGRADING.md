# Upgrading through the November 2026 dependency refresh

This guide is for an existing Seidrum install from before the dependency
upgrade merged in [PR 45](https://github.com/seidrum/seidrum/pull/45)
(merge commit `7cf8246714eb8d8beedf868feebfe2495ab6ca71`, branch head
`5f15f1e455af8229ea8a89e0bc56d07f6cc88102`). The parent of that upgrade on
`main` is `3fe2d52936a4c7f2098f28dd5e0c1209b8a2e1bc`.

Read this before you restart an upgraded kernel on data written by the old
binaries. The knowledge graph, users, and conversations live in ArangoDB and
stay where they are. The eventbus log is a separate redb file, and that file
format changed.

This repository does not ship a redb migrator. The steps in
[Copy an old redb file with a separate program](#copy-an-old-redb-file-with-a-separate-program)
are a procedure. A throwaway probe checked the format behavior on synthetic
rows. That probe is not in this repo, and it was not run on a live install.

## Stop, then find the files

Stop the running processes before you replace binaries or move database
files.

```bash
seidrum stop
```

A systemd unit installed by `seidrum service install` uses the working
directory from the day you installed it (`WorkingDirectory` in the unit).
Stop that unit the same way you usually do (`systemctl stop seidrum` or
`systemctl --user stop seidrum`). For Compose, `docker compose stop` before
you rebuild.

### Eventbus file

`seidrum-kernel serve` opens one redb file:

```text
${EVENTBUS_DATA_DIR:-data}/eventbus.redb
```

The daemon does not set `EVENTBUS_DATA_DIR` and does not change the kernel's
working directory, so the child inherits the directory you started `seidrum`
from. A unit file records that directory as `WorkingDirectory`. A checkout
you start with `seidrum start` from the repo root uses `./data/eventbus.redb`.

The kernel Docker image sets `WORKDIR /app` and the published
`docker-compose.yml` does not set `EVENTBUS_DATA_DIR` or mount a volume on
`/app/data`. Inside that container the file is `/app/data/eventbus.redb`, on
the container's writable layer. Copy it out before you remove the container:

```bash
docker cp <kernel-container>:/app/data/eventbus.redb ./eventbus.redb.bak
```

`~/.seidrum/data/eventbus/` is the directory the legacy NATS launcher would
pass as `--store_dir`. `seidrum start` does not launch that binary. The
eventbus redb file is not in that directory.

### Agent-runtime file

`RedbTurnStore::open` in `seidrum-agent-runtime` also uses redb 5.0.0. The
kernel binary does not depend on that crate and does not open a runtime
database. A stock `seidrum start` has no `runtime.redb`.

If you embedded `RedbTurnStore` yourself, the path is whatever you passed to
`open`. The crate tests use a temporary file named `runtime.redb` and create
it empty. A file that embedded code wrote with redb 2.6.3 is the same
incompatible format as the eventbus file.

### How to tell a redb 2 file from a redb 5 file

redb 2.6.3 and redb 5.0.0 share a 9-byte magic number at the start of the
file:

```text
72 65 64 62 1a 0a a9 0d 0a
```

That is the ASCII bytes `redb` followed by `1A 0A A9 0D 0A`. The format
version is a separate byte at the start of each commit slot: offset 64 and
offset 192. On every file written in the probe below, the two slots held the
same version.

```bash
# Magic.
od -An -t x1 -N 9 data/eventbus.redb

# Commit-slot versions, printed as unsigned decimal.
# 1 or 2: written by redb 2.x. redb 5.0.0 refuses the file.
# 3: file format version 3. A database created by redb 5 uses this.
od -An -t u1 -j 64 -N 1 data/eventbus.redb
od -An -t u1 -j 192 -N 1 data/eventbus.redb
```

`Database::create` in redb 2.6.3, which is what `RedbEventStore::open` and
`RedbTurnStore::open` call, writes version 2 unless the caller opts into
version 3. This repository never calls `Database::upgrade` or
`create_with_file_format_v3`, so a file produced by Seidrum before this
upgrade is version 2.

redb 5.0.0's header parser returns `UpgradeRequired` for versions 1 and 2.
The probe created a version 2 file with redb 2.6.3 and opened it with redb
5.0.0. It did not create a version 1 file. A fresh redb 5 file from the same
probe had version 3 in both slots.

Version 3 is also what redb 2.6.3 writes if something calls
`Database::upgrade()` on a version 2 file. That in-place upgrade is not a
working migration for Seidrum's subject index. See
[Why `Database::upgrade()` is the wrong shortcut](#why-databaseupgrade-is-the-wrong-shortcut).

## What happens if you start on a version 2 file

`RedbEventStore::open` and `RedbTurnStore::open` call `Database::create`. On
a version 2 file, redb 5.0.0 returns an error and, in the probe, left the
file bytes, length, and mtime unchanged. The open path chmods the file to
`0600` only after `Database::create` succeeds, so a refused open does not
change the mode either.

The kernel then exits. The error text is:

```text
failed to open eventbus store at data/eventbus.redb: database error: failed to open redb: Manual upgrade required. Expected file format version 3, but file is version 2
```

The path in that message is the path it tried. `RedbTurnStore::open` fails
with:

```text
store error: failed to open redb store: Manual upgrade required. Expected file format version 3, but file is version 2
```

The daemon writes the kernel's stderr to `~/.seidrum/logs/kernel.log` and
restarts a crashing kernel up to 5 times inside a 300 second window. Compose
sets `restart: unless-stopped` on the kernel service, so a container kept
pointed at the version 2 file restarts until you stop it. Move the file
aside before the next start.

Back up before that start anyway. The probe covered a version 2 file opened
with redb 5.0.0. It also showed that opening a version 3 file produced by
redb 2.6.3's `Database::upgrade()` rewrote the file.

```bash
mkdir -p ~/seidrum-redb-backup
cp -a data/eventbus.redb ~/seidrum-redb-backup/eventbus.redb.$(date -u +%Y%m%dT%H%M%SZ)
# Copy a RedbTurnStore file the same way if you have one.
```

## What the eventbus file holds

ArangoDB holds the brain: entities, facts, content, scopes, tasks,
conversations, users, password hashes, plugin key-value storage, and the
API gateway's persisted JWT revocation list. Those collections are not in
the redb file. `arangodb:3.12` is unchanged.

The eventbus file holds the bus write-ahead log:

| Table | Key | Value | Role |
| --- | --- | --- | --- |
| `events` | `u64` sequence | JSON `StoredEvent` | Event payload, status, per-subscriber delivery state |
| `subject_idx` | `(&str, u64)` | empty | Subject lookups |
| `status_idx` | `(u8, u64)` | empty | Status lookups, including crash recovery |
| `failed_deliveries_idx` | `u64` sequence | empty | Retry scan |
| `subscriptions` | `&str` persisted id | JSON `PersistedSubscription` | HTTP webhook and sync-interceptor registrations |

Delivered and dead-lettered events older than 24 hours are deleted by the
bus compaction task (`DEFAULT_RETENTION`). Pending, dispatching, and
partially delivered events stay until they finish. Webhook `headers` are
stored in plaintext and can contain `Authorization` values. On Unix a
successful open sets the file mode to `0600`.

`seidrum-kernel serve` enables the WebSocket transport and the retry task.
It does not enable the HTTP transport, so a stock kernel's `subscriptions`
table is empty. In-process plugin subscriptions are registered again when
each plugin starts. They are not rows in this file.

`RedbTurnStore` tables, for an embedder who has a file, are
`runtime_records` (`u64` → bytes), `job_definitions` (`&str` → bytes),
`job_runs` (`&str` → bytes), `authorization_audits` (`u64` → bytes), and
`outbound_deliveries` (`&str` → bytes). Values are JSON.

A new redb 5 file is small. The probe's fresh redb 5 database was 72 KiB.
The redb 2.6.3 file with the same few rows was about 3.5 MiB. File size is
not a count of recovered events.

## Rebuild the local redb files

This is the path the stock install supports. You keep ArangoDB. You drop the
on-disk event log and any embedder runtime file, and the new process creates
empty databases.

```bash
seidrum stop
cp -a data/eventbus.redb ~/seidrum-redb-backup/   # if the file exists
mv data/eventbus.redb data/eventbus.redb.v2

# Build the upgraded tree. rustup follows rust-toolchain.toml (1.100.1).
cargo build --workspace --release
seidrum start
seidrum status
```

Use `$EVENTBUS_DATA_DIR/eventbus.redb` when that variable is set. For
Compose, copy the file out of the old container, rebuild, and start with the
version 2 file no longer at `/app/data/eventbus.redb`.

After start:

- `od` on the new file shows commit-slot version 3.
- `~/.seidrum/logs/kernel.log` contains no `Manual upgrade required` line.
- `seidrum status` shows the kernel running, and its restart count stays at 0.
- A plugin that was enabled comes back and subscribes again.
- A fact, conversation, or user you already had is still in ArangoDB.
- A message through Telegram or the CLI plugin still completes.
- Dashboard login with `GATEWAY_API_KEY` still works.

What the rebuild discards:

- Events that had not reached a terminal state, including retries still
  waiting and dead letters younger than the retention window.
- HTTP webhook and sync-interceptor rows, if you had enabled the HTTP
  transport yourself. Register those webhooks again. Rotate any bearer
  token that was stored in their headers and that you treat as sensitive.
- Embedder data in a `RedbTurnStore` file: turn records, job definitions,
  job runs, authorization audits, and outbound delivery records.

## Copy an old redb file with a separate program

There is no in-tree migrator. `cargo test` creates fresh databases. redb
5.0.0 has no `Database::upgrade` method.

A faithful copy has to read the old file with redb 2.6.3 and write a new
file with redb 5.0.0. Those two crate versions cannot be the same dependency
in one package. Use two throwaway packages outside this workspace. Do not
add `redb = "2.6.3"` to the workspace `Cargo.toml` or `Cargo.lock`.

Work on a copy of the backup.

1. Package A depends on `redb = "=2.6.3"`. Open the copy with
   `Database::create` (or `Database::open`). Read `events` and
   `subscriptions` through the typed tables. Keep the value bytes as they
   are. They are serde JSON for `StoredEvent` and `PersistedSubscription`
   in `crates/core/seidrum-eventbus/src/storage/types.rs`.
2. Rebuild the three indexes from each event instead of copying their
   encoded keys. `subject_idx` is `(subject, seq)`, `status_idx` is
   `(status.as_u8(), seq)`, and `failed_deliveries_idx` contains the
   sequence of an event that has at least one delivery in the `Failed`
   state. The definitions are in `crates/core/seidrum-eventbus/src/storage/redb_store.rs`.
3. Package B depends on `redb = "=5.0.0"`. Create a new file. Insert the
   event and subscription bytes, and insert the index keys with redb 5's
   table types. Opening an events-only file with `RedbEventStore::open`
   creates empty index tables. It does not scan `events` and fill them, so
   subject queries, status recovery, and the retry scan miss any rows you
   copied without indexes.
4. Stop the kernel, put the new file at the path it opens, and start.

The same shape works for a `RedbTurnStore` file: copy each table's raw
values with redb 2.6.3 and insert them with redb 5. Those tables use `u64`
or `&str` keys and byte values, which is the same key shape as `events` and
`subscriptions`. The table names are listed above.

What the probe actually did, on synthetic rows only:

- redb 2.6.3 wrote an eventbus file and a runtime file. Both slots were
  version 2. redb 5.0.0 and the real `RedbEventStore::open` /
  `RedbTurnStore::open` refused them with the errors quoted above, and the
  version 2 bytes were unchanged.
- The same logical event rows, subject keys, status keys, and subscription
  bytes inserted with redb 5.0.0 read back.
- A version 2 runtime file was refused. Its five tables were not copied.

That probe was not pointed at a production file, and the programs are not
part of this repository. Run your copy against a backup, check a few
sequences and subjects, and only then replace the live path.

### Why `Database::upgrade()` is the wrong shortcut

redb 2.6.3 implements `Database::upgrade()`, which rewrites a version 2 file
to version 3 in place and returns `true`. redb 5.0.0 will then open that
file. In the probe it read `events`, `subscriptions`, and the fixed-width
`status_idx` key `(u8, u64)`. `subject_idx` failed:

```text
subject_idx has key type (&str,u64) and value type (), but was opened with key type (&str,u64) and value type ()
```

The stored key type name was `(&str,u64)` with classification `Internal`.
redb 5 requested classification `Internal3`, and its legacy classification
for that type is `Internal2`, not the `Internal` tag redb 2.6.3 wrote. The
variable-width `(&str, u64)` subject index is the table that breaks. The
open also changed the file hash, so it is not a read-only check. Seidrum's
tables do not use `Option` keys or values, so the redb 5 `Option` encoding
change does not apply to these tables. `Legacy<T>` does not paper over the
subject-index type tag. Copy the logical rows, as above.

## JWT secret

`JwtService::new` builds HMAC keys with `jsonwebtoken` 12.0.0
(`aws_lc_rs`). `EncodingKey::from_secret` and `DecodingKey::from_secret`
return `Result` and reject an empty secret with `InvalidKeyFormat`. The
service turns that into a panic:

```text
JWT HMAC secret must be non-empty: Error(InvalidKeyFormat)
```

`AuthHandler::new` calls `JwtService::new` whenever `GATEWAY_JWT_SECRET` is
`Some`. Clap produces `Some("")` when the variable is set to an empty
string. Leave the variable unset to keep JWT authentication off. API key
authentication (`GATEWAY_API_KEY`) still works in that configuration.

jsonwebtoken 9.3.1 accepted an empty secret and signed tokens with it.
jsonwebtoken 12 cannot construct a key for that secret, so those tokens
cannot be validated. Set a non-empty secret and issue new tokens.

A non-empty secret still works, including a one-byte secret. A token signed
by jsonwebtoken 9.3.1 with HS256 and the gateway's claim set (`jti`, `sub`,
`iat`, `exp`, `scopes`, `role`, `user_id`) validated under the settings in
`JwtService::validate_token`: expiration checked, leeway 0, algorithm HS256,
`required_spec_claims` cleared. Issue new tokens when you change the secret.
The revocation list stays in plugin storage (ArangoDB) and is loaded on
gateway startup.

The gateway binary exits on the panic, before it serves traffic. The daemon
restarts it under the same 5-restart policy as the kernel.

## Passwords, prompts, mail, and Telegram

**Passwords.** `hash_password` still uses Argon2id, version `0x13`,
`m=65536`, `t=3`, `p=4`. argon2 0.6 draws the salt inside `hash_password`.
`verify_password` parses the stored PHC string and checks it with
`Argon2::default()`. A PHC string produced by argon2 0.5.3 with those
parameters verified on argon2 0.6.0, and a wrong password was rejected.
Existing users keep their passwords.

**Prompts.** The LLM router still renders with `Tera::default()` and
`add_raw_template`. Tera 2.4.0 rendered the five bundled files in `prompts/`
(`assistant.md`, `research.md`, `system.md`, `code-review.md`,
`proactive.md`), including `{% if %}` and `{{ variable }}`. Tera 2 removed
macros and renamed or removed a number of filters (`escape` is
`escape_html`, `as_str` is `str`, `truncate` requires `length`, and several
filters moved to `tera-contrib`). Undefined names are stricter than in Tera
1. Render a custom prompt before you depend on it.

**Email.** `mail-parser` 1.0.3 returns `in_reply_to()` as a list of ids. The
email plugin keeps the first id as the thread id and as `in_reply_to`
metadata. A message with one In-Reply-To id behaves as before. A message
with several ids no longer keeps the whole header text. IMAP and SMTP
settings are unchanged. The lettre crate still sends through rustls. That
path was not exercised against a live mail server.

**Telegram.** teloxide 0.17 wraps the Bot API file id in a `FileId`
newtype. Photo, voice, and document downloads pass the inner string. No
environment variable changed. Markdown cleanup still uses `fancy-regex`
0.20; those call sites were not rewritten and were not retested here.

**Checksums and ids.** SHA-256 package checksums and API-key hashes are
still lowercase hex. `sha2` 0.11's digest type no longer implements
`LowerHex`, so the daemon and the gateway encode the bytes themselves.
ULID values stored in ArangoDB or in JWTs are strings. `Ulid::new()` was
removed upstream. Call sites use `Ulid::generate()`. Existing id strings
stay valid.

## Toolchain, images, and the NATS downloader

| Pin | Before | After |
| --- | --- | --- |
| `rust-toolchain.toml` | 1.88.0 | 1.100.1 |
| Workspace `rust-version` (MSRV) | 1.88 | 1.98 |
| Docker builder | `rust:1.85-slim` | `rust:1.100-slim` |
| Docker runtime | `debian:bookworm-slim` | `debian:trixie-slim` |
| NATS pin inside `download_nats` | 2.10.24 `.zip` | 2.15.3 `.tar.gz` |

`rustup` inside a checkout installs 1.100.1 because of
`rust-toolchain.toml`. The MSRV is 1.98, set by `mail-parser` 1.0.3. A
compiler older than 1.98 can fail the build even if you bypass the toolchain
file.

`rust:1.100-slim` is Rust 1.100.0. Docker Hub has no `rust:1.100.1-slim`
tag. The Dockerfiles copy `Cargo.toml`, `Cargo.lock`, and `crates/`. They
do not copy `rust-toolchain.toml`, so an image build uses the compiler in
the base image. The runtime stage is `debian:trixie-slim` so the image
matches the builder's glibc. Build plugin images from the Dockerfiles in
`crates/`. This docs change did not build or start those images.

GitHub Actions installs Rust with `dtolnay/rust-toolchain@master` and
`toolchain: 1.100.1`. The action has no `1.100.1` ref, so
`dtolnay/rust-toolchain@1.100.1` fails before any step runs. That pin
matters for CI, not for a running install. The workflow also moved
`actions/checkout` to v7, `actions/upload-artifact` to v7,
`actions/download-artifact` to v8, and `softprops/action-gh-release` to v3.

`seidrum setup` and `seidrum start` do not download or launch NATS. The
eventbus runs inside the kernel. `InfraManager::download_nats` still exists
for callers of that function. It now requests

```text
https://github.com/nats-io/nats-server/releases/download/v<version>/nats-server-v<version>-<os>-<arch>.tar.gz
```

and unpacks it with `flate2` and `tar`. The `zip` crate is gone. The
downloader returns immediately when `~/.seidrum/bin/nats-server` already
exists, so an old binary stays until you remove it. It supports Linux and
macOS, `x86_64` (`amd64`) and `aarch64` (`arm64`). A new `seidrum setup`
writes `version: 2.15.3` into `~/.seidrum/infra.yaml` and still does not
download a binary. An existing `infra.yaml` keeps the version it already
has.

## Plugin authors

In-tree crates were updated. An out-of-tree plugin that copies these
dependencies needs the matching API:

| Crate | Change at the call site |
| --- | --- |
| `ulid` 3 | `Ulid::generate()` replaces `Ulid::new()` |
| `rand` 0.10 | `rand::rng()`, `rand::RngExt`, `rand::distr::Alphanumeric` |
| `reqwest` 0.13 | Feature `rustls-tls` is now `rustls`. Enable `query` where you build query strings |
| `sha2` 0.11 | Hex-encode `finalize().as_slice()`. `Output` no longer implements `LowerHex` |
| `jsonwebtoken` 12 | Enable exactly one crypto backend (`aws_lc_rs` here). `from_secret` returns `Result` and rejects an empty key |
| `argon2` 0.6 | `SaltString::generate` is gone. `hash_password` takes the password bytes and salts them |
| `redb` 5 | `begin_read` comes from `ReadableDatabase`. A `get` guard borrows the table, so copy bytes out before the guard drops |
| `mail-parser` 1 | `in_reply_to()` is a list |
| `teloxide` 0.17 | `FileId` is a newtype; the Bot API id string is the inner value |
| `tera` 2 | See the prompt section. Rust filter functions were rewritten upstream |
| `jsonschema` 0.63 | The dashboard still calls `validator_for` and `iter_errors`. That file was not edited. Schema edge cases were not retested |
| `dirs` 7 | `dirs::home_dir()` call sites were left as they are |

`jsonschema` 0.28 and `fancy-regex` 0.14 were direct dependencies. They
resolved to 0.63.2 and 0.20.2. Axum, tokio, clap, serde, and the other
library bumps compiled with the existing call sites. The full table is in
the description of PR 45. Transitive copies of older majors can remain in
`Cargo.lock` because another crate still requires them. Direct dependencies
resolve to the versions above.

`cargo build` can print a future-incompatibility note for transitive
`proc-macro-error2`, pulled in by teloxide. It does not fail the build.

## Checks that did not cover live data

`cargo test --workspace` runs the library and unit tests and skips `#[ignore]`
tests. Seventeen of those ignored tests are the end-to-end tests in
`crates/core/seidrum-e2e` (`builtin_capabilities`, `capability`,
`conversation_crud`, `plugin_lifecycle`, `skill_crud`, `storage`). They need
a running kernel and ArangoDB:

```bash
docker compose -f docker-compose.test.yml up -d
cargo test -p seidrum-e2e -- --ignored
```

One more ignored item is a doctest example in
`crates/core/seidrum-eventbus/src/dispatch/engine.rs`
(`INTERCEPTING_SUBJECT`), marked `ignore` because it is sample code. The
upgrade's CI did not pass `--ignored`. Running the e2e tests would still
create fresh databases. It would not migrate a redb 2 file.

Nothing in the workspace tests opens a redb file written by redb 2.6.3. The
synthetic probe described above is the check that was done for the format
break. Docker images were not built or started for this guide.
