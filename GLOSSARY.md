# NoctiForge

NoctiForge stores executable artifacts and runs digest-addressed invocations.

## Language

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
