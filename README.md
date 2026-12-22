# NoctiForge

## Local invocation and artifact caching

The CLI stores artifacts in `/var/lib/noctiforge/cli` (the current user needs
write access). Invocation always runs locally through the worker and WASM runtime.
An optional remote endpoint is used only to retrieve missing artifacts, which
are verified and cached locally for subsequent offline invocation.

```sh
cargo run -p cli -- import ./function.wasm
cargo run -p cli -- push <digest> --remote https://artifact.example.com
cargo run -p cli -- clean --dry-run
cargo run -p cli -- clean
cargo run -p cli -- invoke <digest> '{}' --remote https://artifact.example.com
# After caching, no server is needed:
cargo run -p cli -- invoke <digest> '{}'
```

Both `invoke` and `push` accept `NOCTIFORGE_ARTIFACT_ENDPOINT` instead of
`--remote`; an explicit flag takes precedence. HTTP endpoints can be used for
local development, for example `http://127.0.0.1:50051`. HTTPS uses native
certificate roots and verifies the server certificate.

## Worker gRPC service

Run `cargo run -p noctiforge-worker -- --storage-path ./worker-artifacts` to expose
local worker execution at `127.0.0.1:50052`. The service shares the existing worker
core, artifact resolver and runtime instance pool; it does not change local CLI
invocation. See [the worker guide](apps/worker/README.md) for all configuration
flags, a working grpcurl example, remote artifact resolution and shutdown behavior.

## Cleaning local storage

`clean` asks for confirmation before removing local blobs and manifests.
`clean --yes` skips confirmation; `clean --dry-run` reports eligible files and
logical file bytes without deleting anything. Cleanup preserves the repository
root and unrelated files, never follows artifact symlinks, and never contacts or
modifies the remote repository. Actual disk space reclaimed may differ from
logical file size because of filesystem allocation and hard links.

**Warning:** locally imported artifacts that have not been pushed remotely may
be permanently lost. Do not run cleanup concurrently with imports or invocation.