# Structured user questions

Enable `ask_user_question` explicitly in the host `tools` list. It is disabled by default. The tool accepts a question, one to eight distinct choices, and an optional `multiple` flag. A free-form custom answer is always offered as the final choice.

The server validates the answer against the current question. Answers are user input, not tool approvals. A choice labeled with permission language still cannot change execution policy, sandbox access, credentials, or billing.

## Terminal input

A pending question replaces the composer area with the question and its choices instead of opening a separate centered dialog. The transcript stays visible, and the footer shows the active controls. It does not edit the chat draft or queued follow-up messages.

1. Use Up and Down to select a choice.
2. For multiple-choice questions, use Space to toggle choices.
3. Use Tab to move to the always-available custom answer. Paste is bounded to 2,000 bytes, and a long answer wraps under the `Custom:` label instead of being cut off at the right edge. Ctrl+W, Ctrl+Backspace, or Alt+Backspace deletes the previous word while editing the answer. Use Tab to return to choices.
4. Use Enter to submit, or Esc to cancel the question. While the answer is pending, repeated keys do not submit it again.
5. Use PageUp and PageDown to scroll the question text. Ctrl+D still exits the client.

Cancelling a question returns a cancelled answer. It does not approve an action or cancel the whole agent turn. Closing the connection cancels a waiting tool. The dialog also closes after tool cancellation or a session change.

## Headless input

Read the `question_state` event. Send `answer_question` with the current session and question identities. Use zero-based choice indices, an optional custom string, and an explicit cancellation flag. A stale or repeated answer fails.

See [protocol.md](protocol.md#structured-questions) for the wire contract. Pending questions are not replayed after restart. The tool has a five-minute deadline. Only one pending question is allowed.
