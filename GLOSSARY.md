# NoctiForge

NoctiForge stores executable artifacts and runs digest-addressed invocations.

## Language

**Artifact publication**:
Making a locally stored artifact's manifest and referenced blob available together in a destination repository, with their expected digests. Publication is all-or-nothing: it must not leave only part of the artifact published or remove content belonging to an already-published artifact.

**Manifest schema version**:
The version of the artifact description format declared by a manifest. Publication accepts only versions understood by the destination.
