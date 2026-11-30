# Inspect and reconcile uncertain tool effects

Spore does not replay a tool call after an uncertain outcome. A durable intent does not prove that an effect happened. A missing outcome does not prove that the tool did nothing. Speculative early starts are limited to effect-free read-only tools and write no intent until the final assistant response adopts them, so an aborted or unadopted early start leaves no durable tool record.

Stop the session server before recovery. The recovery command requires the journal lock. It does not start a model, authentication flow, sandbox worker, or tool.

## Procedure

1. Inspect the saved session:

   ```text
   spore-server inspect SESSION --state-dir STATE_DIR
   ```

   The report contains prompt and tool identities plus saved-proposal, intent, and outcome flags. It does not print tool arguments or output.

2. Inspect the actual workspace and any external system that the tool could affect. Determine whether the effect completed or the tool did not run. If the outcome remains unknown, do not guess.

3. Write a reviewed UTF-8 evidence file of at most 2,000 bytes. Describe the inspection result. Do not include credentials, tokens, or other secrets. Evidence is saved in the session and can enter later model context.

4. Record the decision for the exact identities from the inspection report:

   ```text
   spore-server reconcile SESSION --state-dir STATE_DIR --prompt-id N --tool-call ID --decision completed --evidence REVIEWED_FILE
   ```

   Use `--decision not-run` only when inspection supports that decision. Neither decision runs the tool again.

5. Repeat inspection until every unresolved call has an explicit decision. Then resume normally. A repeated identical decision is idempotent. Changed evidence or a changed decision under the same identity is rejected.

## Boundaries

Recovery appends a strict `tool_reconciliation` record. It does not rewrite complete historical records. Normal journal opening can still trim an incomplete final line according to the existing crash-recovery contract.

Restored model history receives a tool-result message labeled as user-supplied reconciliation evidence. It is not presented as a fresh execution result. A `not-run` result is marked as an error. History display preserves the original call and adds a separate reconciliation section.

An unanswered tool call no longer blocks the conversation. Restoring history closes it with an error result that names the interrupted call and states that its effect is unknown, so the session stays usable without a replay. The journal is unchanged; inspection and reconciliation still report the call until a decision is recorded. Automatic startup resume keeps skipping such a session, and branching still refuses to copy one.

Reconciliation is an explicit host-side command, not a model-facing tool or RPC grant. The command cannot approve a sandbox change, billing route, or future tool call. Session and prompt ownership, strict fields, bounded evidence, and journal locking remain enforced.

Malformed legacy intents without a saved assistant proposal or owning prompt cannot be repaired by guessing a result. Their inspection report identifies the missing proposal. Keep the original journal and inspect possible effects.
