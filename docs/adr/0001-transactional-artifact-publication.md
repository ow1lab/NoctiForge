# Transactional artifact publication with SQLite

Artifact publication must make a manifest and its referenced blob available together, survive crashes after confirmed success, and permit safe retries after lost confirmation. Store new publications in SQLite transactions behind the repository interface rather than maintaining a custom filesystem commit journal; retain existing filesystem artifacts as a read fallback and keep independent local cache writes separate from publication.

The CLI and artifact server use one publication operation instead of separate remote blob and manifest writes, which could leave abandoned blobs. Keep the evolving `v0` protobuf namespace and use the manifest's existing schema version for format acceptance. One artifact-server process owns each storage directory; multiple workers and CLI clients share that server. Authentication and authorization remain outside this change.

## Consequences

SQLite owns private staging, durable commit and recovery; temporary transaction data must never be treated as published content. A lost response after commit means the outcome is unknown, not that publication rolled back. Existing orphan blobs are not automatically deleted, and local cleanup must remove transactional storage as well as legacy cache files while no repository users are active.
