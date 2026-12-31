# Page targets and assertions

These rules support the planned browser page actions. No browser adapter uses them yet.

- A page reference names the browser, scope, and document. A change in any part makes it stale.
- A mutation needs exactly one matching element.
- An assertion keeps absent, `null`, `false`, zero, and empty text distinct.
- A wait reports `met`, `expired`, or `cancelled`.
- A page log keeps at most 64 KiB and reports truncation.

Page evaluation must use the existing execution and approval rules. No evaluation path exists yet.
