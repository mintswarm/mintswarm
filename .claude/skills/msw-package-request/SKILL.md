---
name: msw-package-request
description: "Record a mintswarm design or decomposition approval package the session posted by hand as the item's decision request. Use right after posting such a package."
allowed-tools: Bash(bash .claude/skills/msw-package-request/package-request.sh *)
---

# msw-package-request

Run:

```
bash .claude/skills/msw-package-request/package-request.sh ISSUE design|decomposition PACKAGE_URL
```

PACKAGE_URL is the comment URL of the approval package the session just posted on the issue (Session procedure in `.mintswarm/dogfood/github/README.md`, step 19 for a design, step 11, item 4, for a decomposition). The script reads the comment through `bot-gh.sh` and, when the bee wrote it and its first line is `<!-- mintswarm: <kind> approval package -->`, records it as the item's `decision_requested` with `tool fact request --kind design_approval --stage design` or `--kind decomposition_approval --stage decompose`, the comment's URL and GitHub's `created_at`. It makes no tracker write.

**Facts:** one `decision_requested` and the `wait_started` it opens. The judged decomposition path records its own request, so this skill follows only the packages the session posts by hand.

**Refusals:** `not-a-package`, `fact-not-recorded` (the fact was not written; the package stands). Every refusal prints a `refused: <code>` line to stderr and exits 1; match the code, never the wording. Exit 2 is any other failure, named on stderr.

Run it from the root of the checkout or worktree the session runs in: the skill uses that copy of its script, and the script resolves its helpers and the dogfood scripts from its own location. Running it again for the same package writes the same fact ids.
