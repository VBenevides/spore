---
name: format-commit
description: "Format commit messages with the project type(scope) style. Explicit invocation also creates the requested commit unless the user requests message-only output."
disable-model-invocation: true
---

# Format Commit

## Invocation and commit authorization

Explicit user invocation of `/skill:format-commit` authorizes a commit for the requested changes.
If the user requests message-only output or review, do not commit.
Loading this skill from another workflow does not authorize an additional commit.
Follow that workflow's commit scope and checkpoints instead.

## Commit procedure

1. Inspect the repository instructions, branch, and `git status --short`.
2. Inspect `git diff` and `git diff --cached`.
3. Identify the requested changes. If their scope is unclear, ask the user before staging.
4. Preserve unrelated changes and existing staged work. Do not include them in the commit.
5. Run only the checks for the files and behavior in this commit.
   - Test only the changed packages or modules and their direct dependents.
   - Format, lint, and build only when the changed files affect these checks.
   - For documentation or text changes only, do not run code tests or builds.
   - Reuse a passing result if no relevant file changed after it.
   - Do not run the full suite unless the user requests it. This rule overrides a general pre-submission command list.
   - Report failures and unavailable checks. Do not claim checks that did not run.
6. Stage only the requested paths or hunks. If unrelated staged work prevents isolation, stop and ask the user.
7. Review the staged diff for scope, secrets, and accidental files.
8. Format the message with the rules below. Create the commit with the prescribed transport.
9. Verify the message with `git log -1 --format=%B`. Check `git status --short`.
10. Report the commit hash, verification results, and remaining changes.

Do not create empty commits. If no requested changes remain, report that result.
Do not amend commits, rewrite history, push, or bypass hooks without separate user authorization.
If a check or commit fails, report the cause. Do not conceal the failure.

## Required output writing

Apply `ste-writing` to all new commit-message prose and output explanations.
Read [references/STE_WRITING.md](references/STE_WRITING.md) before writing. The bundled rules work offline.
Use strict mode for instructions and safety text. Use STE-flavored mode for descriptive commit text.
Complete the required writing review before returning a message.
Preserve the required message syntax, technical names, hashes, and literal evidence.

Use this format:

```text
type(scope): short imperative phrase

- topic: imperative change - reason

  One to three sentences about the cause, the tradeoff, or the evidence.

- topic: imperative change - reason

  One to three sentences about the cause, the tradeoff, or the evidence.
```

Select an applicable type: `feat`, `fix`, `docs`, `refactor`, `test`, `build`,
`ci`, `perf`, or `chore`. Replace `scope` with the affected project component.

Subject rules:

1. Keep the subject at 72 characters or fewer.
2. Describe one topic. Split unrelated work into separate commits.
3. Start the phrase with an imperative verb.

Body rules:

1. Write one bullet for each part of the change.
2. Use the form `topic: imperative change - reason`.
   The reason explains why the part exists.
3. Add one paragraph after each bullet. Indent the paragraph by two spaces so
   it stays inside the list item. Limit the paragraph to three sentences.
4. Use the paragraph for the detail that the bullet cannot carry: the cause,
   the tradeoff, or the evidence. Do not repeat the bullet.
5. Keep the body readable without the diff.

Optional footers go after a blank line, one line for each footer:

```text
Verified: <command> -> <result>
Refs: #<issue>
```

Add `Verified:` only when the command ran. Add `Refs:` or `Closes:` only for a
tracked issue. Do not point a footer at `TODO.md`, because an ignored TODO file
does not live in the commit.

Do not put these items in the message:

- a restatement of the diff or an inventory of changed files.
- reviewer instructions or task assignments.
- an AI attribution or a generated-by line.
- a claim about a check that did not run.

## Breaking changes

Follow Conventional Commits 1.0.0: https://www.conventionalcommits.org/en/v1.0.0/

For every breaking change, use an uppercase `BREAKING CHANGE:` footer as the
final footer, at the end of the commit message. Separate the footer section from
the body with a blank line. Put any other footers before this footer. Describe
the incompatibility and the required migration. Omit this footer for non-breaking
changes; any commit type can introduce a breaking change.

```text
feat(api): require explicit request versions

- request validation: require a version field - prevent ambiguous requests

  Clients sent a different body shape in each release. The new check rejects a
  request that omits the field.

- tests: cover missing versions - verify rejection behavior

  The suite sends an empty version and a numeric one. Both calls must fail.

BREAKING CHANGE: Requests without a version field are rejected. Add a version field to every request.
```

The optional `!` marker cannot go at the end of the message. Conventional
Commits requires it immediately before the subject's colon:
`type(scope)!: short imperative phrase`. Prefer the final `BREAKING CHANGE:`
footer instead of `!` for this project's fixed-position convention. If `!` is
also used, keep the final footer to explain the incompatibility and migration.

## Commit message transport

Build multiline messages with physical line breaks. For every multiline commit,
use `git commit -F -` with a quoted heredoc:

```sh
git commit -F - <<'EOF'
type(scope): short imperative phrase

- topic: imperative change - reason

  One to three sentences about the cause, the tradeoff, or the evidence.
EOF
```

Keep each message line on its own source line between the `EOF` markers. Do not
put an escaped newline or the whole multiline message in one `-m` argument.
That transport stores escape text instead of line breaks.

Verify with:

```sh
git log -1 --format=%B
```
