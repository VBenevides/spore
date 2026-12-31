# Browser session lifecycle

`BrowserSession` keeps one browser worker for one Spore session.
It is not a browser adapter or a registered tool. No real browser uses it yet.

- `Start` reuses a healthy browser. A fresh start closes the old browser and makes new references.
- A fresh start during an action cancels the action and returns busy. Retry after the action returns.
- `Execute` accepts only the current reference.
- A worker must report that it stopped and stayed healthy. Otherwise the session fails.
- A stage policy change revokes the live browser. `Close` still cleans it up.
- The host must call `Close` when the Spore session ends.

The contract has no persistent profiles. The legacy `browser` batch contract does not change.
