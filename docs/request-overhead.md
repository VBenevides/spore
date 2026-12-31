# Offline request overhead

## Method

`TestOfflineRequestBudgetMatrix` captures full requests at the provider boundary.
It uses isolated state, synthetic projects, and a provider fixture. It makes no paid or live provider calls.
The byte counts use deterministic JSON after workspace and state path normalization.
They do not measure provider wire encoding. The test also reports system bytes, schema bytes, and a request SHA-256.

Token counts from `EstimatedTokens()` are estimates, not provider usage.
Provider tokens and costs remain unknown and appear as `null`.
The hashes identify individual captured requests. Ephemeral context can change them between runs.
Do not reuse a result after prompts, schemas, settings, or binaries change.

Run the fixture with:

```sh
TMPDIR=/tmp CGO_ENABLED=0 go test -tags grammar_subset,grammar_subset_bash -count=1 -run '^TestOfflineRequestBudgetMatrix$' -v ./internal/harness
```

## Presentation-guidance change

The baseline used the harness before the wording change, with the new capture fixture.
Both runs enabled ADHD presentation guidance. The change removes repeated wording, not presentation requirements.
It leaves tool schemas and the pinned slim prompt unchanged.

| Request fixture | Before bytes | After bytes | Difference |
| --- | ---: | ---: | ---: |
| Empty project | 5440 | 5329 | -111 |
| Small project | 5468 | 5357 | -111 |
| Large project | 7521 | 7410 | -111 |
| Slim | 4470 | 4470 | 0 |
| Mixed, slim instructions | 4415 | 4415 | 0 |
| PLAN | 4560 | 4449 | -111 |
| Deferred web tool | 7251 | 7140 | -111 |
| Loaded web tool | 7736 | 7625 | -111 |
| Custom base and append | 4057 | 3946 | -111 |
| Unicode project path | 5456 | 5345 | -111 |
| Reviewed project reference | 5918 | 5807 | -111 |
| Skill names | 5527 | 5416 | -111 |
| Child prompt | 5796 | 5685 | -111 |

All fixtures completed with one scripted model call before and after the change.
The regular schema remained 2295 bytes for the four core tools. Slim remained 2650 bytes.
These results show a small byte reduction. They do not show better task quality, provider latency, cost, or model compliance.
A shorter prompt can require more repairs in a real model run. No such run was authorized or performed.

The complete harness suite passed after the change. Optional reference-oracle, retained-heap, and live persistent-shell checks were skipped by their existing gates.
