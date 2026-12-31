# NoctiForge CLI

Import WASM functions, publish artifacts, execute functions locally, and clean the
local artifact cache. `invoke` uses the worker core and WASM runtime in-process;
it does not call the worker or scheduler gRPC services.

For standalone Linux downloads that need neither Nix nor Rust at runtime, see
the [CLI archive guide](../../docs/cli-archives.md). Keep the extracted directory
together and use its `noctiforge` launcher in place of `cargo run -p cli --`.

The development commands below run from the workspace root with the repository's
Rust toolchain. Use `nix develop` if you use the supplied Nix development environment.

## Quick start

The CLI defaults to `/var/lib/noctiforge/cli` for local storage. Use the global
`--storage-path <PATH>` option to select a different repository for **all** commands
(`import`, `push`, `invoke`, and `clean`). The option works before or after the
subcommand, accepts relative paths, and requires write access to the selected
repository. Omitting it preserves the default repository. Normal repository opens
create the selected directory and its persistent `.repository.lock` coordination
file if missing; the SQLite database is created on the first write. Help does not
open storage, and cleaning a missing directory does not create it.

Build a WASM function implementing the [runtime's SDK ABI](../../runtime/wasm/README.md),
then import and invoke it:

```sh
STORAGE_PATH="$PWD/local-artifacts"
DIGEST=$(cargo run -p cli -- --storage-path "$STORAGE_PATH" import ./function.wasm)
cargo run -p cli -- --storage-path "$STORAGE_PATH" invoke "$DIGEST" '{}'
```

Import compresses the WASM file with Zstandard, builds a schema-version-1 WASM
manifest, and atomically publishes the blob and manifest to local storage. A
failed publication does not leave a partially imported artifact. The printed
digest identifies the **manifest**, not the WASM blob.
Invocation passes the payload argument as bytes, with a default invocation
context. SDK functions typically expect JSON.

## Commands

| Command | Purpose |
| --- | --- |
| `import <PATH> [--manifest-template <YAML>]` | Compress and store a WASM artifact locally; print its manifest digest |
| `invoke <DIGEST> <PAYLOAD> [--remote <URL>] [--resource-policy <YAML>]` | Execute locally with shared resource policy, retrieving missing artifacts from an optional remote |
| `push <DIGEST> --remote <URL>` | Validate and atomically publish a local artifact; print the published digest |
| `clean [--dry-run] [--yes]` | Preview or remove local cached and published artifacts |

Use `cargo run -p cli -- --help` or append `--help` to a subcommand for usage.
Logs go to stderr; set `RUST_LOG=debug` for diagnostics. Successful `import` and
`push` commands write only the manifest digest followed by a newline to stdout.
Invocation output goes to stdout, preserving exact response bytes when piped or
redirected. Function-level problems are reported as command errors.

Exit status is `0` for success (including cancelled cleanup), `1` for runtime
failures, and `2` for invalid command-line arguments. Runtime failures produce a
diagnostic on stderr; failed import/push commands do not print a success digest.
Input-file failures identify the artifact input, manifest template, or resource
policy path even when logging is disabled. Exact diagnostic wording is not a
stable interface.

## Resource declarations and operator policy

`import --manifest-template artifact.yaml` accepts optional human-authored
`resources` declarations. Import derives the complete schema/runtime/blob
descriptor, leaves the input template unchanged, and stores the artifact locally.
Changing a declaration and reimporting creates a different immutable identity;
`push` remains explicit. Import without a template remains supported.

`invoke --resource-policy worker-policy.yaml` configures the same default limits
and hard ceilings as the daemon, not declarations in the artifact. See the
[resource-policy guide](../../docs/resource-policy.md) for all YAML field names,
units, defaults, phase allowances, public failures and isolation limitations.

## Publishing and remote caching

Start the [artifact server](../artifact/README.md) in another terminal:

```sh
cargo run -p artifact -- --storage-path ./remote-artifacts
```

Publish an imported artifact and invoke it:

```sh
cargo run -p cli -- --storage-path "$STORAGE_PATH" push "$DIGEST" --remote http://127.0.0.1:50051
cargo run -p cli -- --storage-path "$STORAGE_PATH" invoke "$DIGEST" '{}' --remote http://127.0.0.1:50051
```

Both `push` and `invoke` accept `NOCTIFORGE_ARTIFACT_ENDPOINT` instead of
`--remote`; an explicit flag takes precedence. Push requires an endpoint.
Endpoints support HTTP for local development and HTTPS with native certificate
roots and server-certificate verification. One artifact server can serve many
CLI clients. There is no client authentication or authorization: use the server
only on a trusted network, with access restricted by your deployment. HTTPS
verifies the server; it does not authenticate clients.

Push loads and validates the complete local artifact before publishing it through
the remote repository's atomic publication operation. The manifest digest, blob
digest, descriptor size, and manifest schema are checked; only schema version 1
is currently supported. The destination commits the manifest and blob together,
without partial artifacts or removal of content already published by another
client. Repeating an import or pushing the same artifact again is idempotent and
does not create duplicate artifacts. Legacy blob/manifest upload calls are not
used as a fallback if the server does not support atomic publication.

A failed remote call can report an **unknown publication outcome** if the request
may have committed but its response was lost. This is not a confirmed rollback:
the command fails without printing a success digest and does not retry
automatically. Retry the same digest with `push` (or repeat the same `import` for
a local unknown outcome); digest-addressed publication safely converges without
duplicates. Other publication failures leave no partial artifact.

Invocation checks local storage first. Missing remote artifacts are verified and
cached locally; after caching, invocation works without the remote server.
Specifying a remote never moves execution to that server.

## Cleaning local storage

```sh
cargo run -p cli -- --storage-path "$STORAGE_PATH" clean --dry-run
cargo run -p cli -- --storage-path "$STORAGE_PATH" clean
# Skip interactive confirmation:
cargo run -p cli -- --storage-path "$STORAGE_PATH" clean --yes
```

**Unpublished local imports may be permanently lost.** Cleanup removes legacy
`blob/` and `manifest/` contents and the transactional `publication/` store.
Cleanup is **strictly local** to the selected `--storage-path`: it never contacts
the remote repository and cannot delete remotely published artifacts. Remote
per-artifact deletion is not part of this command.

Stop all users of the selected local directory before destructive cleanup.
Repository handles hold shared advisory locks for their entire lifetime,
including idle servers/workers and background storage work whose caller was
cancelled. Destructive cleanup requires a nonblocking exclusive lock; if that
same directory is in use, it fails with a diagnostic on stderr and exit status
`1`. `--yes` bypasses confirmation, not this protection. Conversely, opening a
repository during deletion fails promptly and can be retried after cleanup.
Separate local and server directories do not block each other.

`--dry-run` remains available while the repository is active: it only previews
eligible files. Its output explains that counts may change and actual cleanup
may fail because exclusive access is unavailable. The CLI does not reserve the
repository while waiting for confirmation; after confirmation it acquires
exclusive access and rescans before deleting. EOF or a negative answer cancels
without deleting anything.

Cleanup preserves the repository root, `.repository.lock`, and unrelated files,
and does not follow artifact symlinks. Never remove or replace the coordination
file, rename/replace the root, or mutate its parent paths while it is in use:
coordination assumes a trusted, stable local filesystem namespace and cooperating
NoctiForge processes. Advisory locks cannot protect against manual filesystem
deletion or raw external SQLite clients; stop those users separately. Locks must
be supported by the selected filesystem. Reported bytes are logical file sizes,
not guaranteed reclaimed disk space.

## Development

```sh
cargo build -p cli
cargo test -p cli
```

See the [worker guide](../worker/README.md) for long-running gRPC execution and
the [scheduler guide](../scheduler/README.md) for routing across workers.
