# Domain Docs

This repo uses a single-context layout:

- `GLOSSARY.md` at the repo root: domain vocabulary.
- `docs/adr/`: architectural decision records.

## Before exploring

Read `GLOSSARY.md` and ADRs relevant to the area being explored.

If these files do not exist, proceed silently. Domain modeling creates
them lazily when terms or decisions are resolved.

## Use the glossary's vocabulary

Use defined domain terms in issue titles, proposals, hypotheses, and
test names. Respect any synonyms the glossary explicitly avoids.

If a needed concept is absent, reconsider whether it belongs to the
domain; note genuine vocabulary gaps for domain modeling.

## Flag ADR conflicts

Surface contradictions with existing ADRs explicitly rather than
silently overriding them. Identify the ADR and explain why it may
be worth reopening.
