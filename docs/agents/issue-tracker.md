# Issue tracker: GitHub

Issues and specs live in GitHub Issues for `ow1lab/NoctiForge`.
Use the `gh` CLI for all operations.

## Conventions

- Create: `gh issue create --title "..." --body "..."`.
  Use a heredoc for multiline bodies.
- Read: `gh issue view <number> --json number,title,body,labels,comments`.
- List: `gh issue list --state open --json number,title,body,labels,comments`.
  Add label and state filters as needed.
- Comment: `gh issue comment <number> --body "..."`.
- Apply or remove labels: `gh issue edit <number> --add-label "..."`
  or `--remove-label "..."`.
- Close: post the explanation as a comment, then run
  `gh issue close <number>`. Comment separately even if already closed.

Before the first issue creation in a session, verify the target with
`gh repo view --json nameWithOwner`. The expected repo is
`ow1lab/NoctiForge`; confirm with the user if it differs.

## Parent issues and dependencies

Use native GitHub sub-issues and dependencies where available:

- Parent/child: `gh issue create --parent <parent> ...` or
  `gh issue edit <parent> --add-sub-issue <child>` (`gh` 2.94+).
- Blocking: `gh issue create --blocked-by <n>,<n> ...` or
  `gh issue edit <child> --add-blocked-by <blocker>` (`gh` 2.94+).

On older CLI versions, use the GitHub API:

- Sub-issue:
  `gh api --method POST repos/ow1lab/NoctiForge/issues/<parent>/sub_issues -F sub_issue_id=<child-db-id>`.
- Dependency:
  `gh api --method POST repos/ow1lab/NoctiForge/issues/<child>/dependencies/blocked_by -F issue_id=<blocker-db-id>`.

Database IDs come from
`gh api repos/ow1lab/NoctiForge/issues/<number> --jq .id`;
they are not issue numbers or node IDs.

If native relationships are unavailable, put `Part of #<parent>` and
`Blocked by: #<n>, #<n>` at the top of the child body, and list children
in the parent's task list. A ticket is unblocked when every blocker is closed.

Count open native blockers with:
`gh api repos/ow1lab/NoctiForge/issues/<number> --jq .issue_dependencies_summary.blocked_by`.

## Pull requests as a triage surface

**PRs as a request surface: no.**

Set to `yes` to include external PRs as feature requests in triage.
When enabled, use `gh pr view`, `gh pr diff`, `gh pr comment`,
`gh pr edit`, and `gh pr close` for the corresponding operations.
Read both the PR body and comments.

List external PRs with:

    gh api --paginate 'repos/ow1lab/NoctiForge/pulls?state=open' \
      --jq '.[] | select(.author_association | IN("OWNER","MEMBER","COLLABORATOR") | not) | {number, title, author: .user.login, author_association, labels: [.labels[].name]}'

GitHub shares issue and PR numbers. When the type is unclear,
try `gh pr view <number>` and fall back to `gh issue view <number>`.

## Skill operations

- "Publish to the issue tracker": create a GitHub issue.
- "Fetch the relevant ticket": read the GitHub issue and its comments.

## Wayfinding operations

- Map: a single issue labelled `wayfinder:map`, with Notes,
  Decisions-so-far, and Fog sections.
- Child ticket: a sub-issue of the map, labelled
  `wayfinder:<type>` (`research`, `prototype`, `grilling`, or `task`).
  Use the parent/child fallback above when needed.
- Frontier: choose the first open child in map order with no assignee
  and no open blocker.
- Claim: `gh issue edit <number> --add-assignee @me`;
  this is the session's first write.
- Resolve: comment with the answer, close the ticket, then add a gist
  and ticket link under the map's Decisions-so-far section.
