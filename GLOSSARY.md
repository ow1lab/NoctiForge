# NoctiForge

NoctiForge stores executable artifacts and runs digest-addressed invocations.

## Language

**Invocation ID**:
The correlation identifier for one invocation, linking its handling, scheduling, execution, artifact resolution, and completion wherever those operations occur.
_Avoid_: Trace ID, Correlation ID as separate identifiers for the same invocation

**Invocation system log**:
A record of platform work performed for an invocation, such as scheduling, artifact resolution, or execution-instance creation, correlated by its **Invocation ID**.

**Invocation guest log**:
Output printed by the invoked user program, correlated by its **Invocation ID**. Its content belongs to the user program, not to the platform's operational diagnostics.

**Artifact publication**:
Making a locally stored artifact's manifest and referenced blob available together in a destination repository, with their expected digests. Publication is all-or-nothing: it must not leave only part of the artifact published or remove content belonging to an already-published artifact.

**Manifest schema version**:
The version of the artifact description format declared by a manifest. Publication accepts only versions understood by the destination.

**Worker default limits**:
The resource limits a Worker applies when an artifact omits corresponding **Artifact-requested limits**.

**Artifact-requested limits**:
Optional resource limits declared by an artifact for its invocations. Each declared limit replaces the corresponding **Worker default limits** only if it does not exceed the **Worker hard ceilings**.

**Worker hard ceilings**:
The maximum resource limits a Worker permits an artifact to request. An artifact requesting a limit above a ceiling is incompatible with that Worker.
