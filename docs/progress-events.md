# Headless command progress bounds

The harness tool boundary returns one terminal result. It does not emit each command-output chunk as a progress event.
The agent emits `tool_started` and one `tool_finished` event for the tested command.
Command redraws therefore do not produce repeated JSON-RPC output updates.
The server forwards these events to interactive clients too. No production coalescer was added.

## Offline measurement

`TestHeadlessCommandOutputEventBudget` exercises both default presets through the real tool and agent interfaces.
Its backend is a fixture, not a live shell. Each case produces one output-bearing terminal event:

| Input | Input bytes | Output-bearing events |
| --- | ---: | ---: |
| Empty output | 0 | 1 |
| One short result | 5 | 1 |
| 10000 redraws and a final line | 90006 | 1 |
| Failure with partial output | 15 | 1 |
| Timeout with partial output | 26 | 1 |
| Cancellation result with partial output | 17 | 1 |

Each terminal reply stays below 65536 bytes. Raw captures retain the exact fixture output and status.
The durable tool outcome matches the terminal event. Existing cancellation fixtures cover actual context cancellation separately.

Job-store notifications use a one-slot latest-state watch. The slow-client fixture publishes 10000 sequences to two clients.
The fast client receives ordered states. The slow client retains one pending state with sequence 10000.
Durable per-job outcomes remain separate from these coalesced notifications.
Existing job and server tests check interleaved jobs, terminal status, persistence, and completion delivery after reconnect.

These checks show no missing bound for command-output progress in the current harness.
They do not measure UI redraw latency or real provider performance.
