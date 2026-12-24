# Phase 0 compatibility report

Status: blocked. This report records inspection, not a working desktop engine.
The engine location is `extensions/compuser-use`. The directory spelling is intentional.

## Local probes

| Check | Observed result | Scope of evidence |
|---|---|---|
| `timeout 5 swaymsg -t get_version` | Sway 1.12 returned version JSON | IPC connectivity only, not targeting or input |
| `timeout 5 grim -h` | Help lists region, output, scale, and foreign-toplevel capture options | Helper availability only, not capture permission or safe window scope |
| `command -v wtype` | No executable found | The selected prototype keyboard helper is unavailable |
| Desktop environment variables | Wayland, Sway, session D-Bus, and runtime variables are set | Presence only, not AT-SPI service health or consent |
| Disposable fixture commands | `gtk4-demo`, `gtk3-demo`, `qdbus`, `chromium`, and `foot` were not found | No fixture compatibility claim |
| `command -v Xwayland` | Executable found | Installation only, not AX or input compatibility |

No screenshot, window inventory, AX tree, clipboard content, or user application data was collected.
No focus command, keyboard event, or pointer event was sent.
No package was installed, and no privilege escalation was attempted.

## Pinned reference inspection

The inspection fetched public license files through the GitHub API at each recorded revision.
Each license contains the MIT permission grant and notice-retention requirement.
This establishes the repository license, not every dependency or bundled component license.

| Reference | Revision | License | License file SHA-256 |
|---|---|---|---|
| `agent-sh/computer-use-linux` | `6a1dc07cf4db7671fa40188cdd768ef6c5967b2d` | MIT | `865367984df228c2bbf9df7e790b26c3b083376b705375db36a8a032daa03a25` |
| `can1357/oh-my-pi` | `a5f826f1852f60006122faf97da8a784dee50396` | MIT | `16c45f9d667442781f03fa198914cc39abcaa48ec5ed8f644643e554ca2fbf63` |
| `alex-oleshkevich/wayland-mcp` | `a0f6ae36f7cd3b1968fbe76cc0cda91168478e1c` | MIT | `2b44ad7005d10c7e4cae1318a26b7ce11a7eecd83997a2d722283e44d588a68f` |

The URLs use `https://github.com/<reference>/blob/<revision>/LICENSE`.
No reference source code was copied into this repository.
Transitive license review remains required before code reuse.

### Design evidence

- `computer-use-linux` documents AT-SPI observations, snapshot-bound references, cached tree queries, bounded captures, and compositor-specific input routes.
- Its README rejects coordinate input without a supported route. Its batch and optional scripting contracts differ from this project's proposed contract.
- OMP documents a persistent worker and one active run. It separates inspection from execution and exposes cancellation through its runtime.
- OMP also documents host-accessible JavaScript and optional takeover fallback. Neither behavior is a safe default for this engine.
- `wayland-mcp` documents `shot_id` checks against layout changes and portal consent. Its current sandbox documentation names niri.
- These statements describe pinned documentation. They do not establish local compatibility or API equivalence.

The inspection covered the pinned READMEs, OMP's `docs/tools/computer.md`, and the available Rust manifests.
The first two documents exceeded the initial 64 KiB bound. A later bounded inspection used a 512 KiB ceiling.
The `wayland-mcp` `pyproject.toml` lookup returned HTTP 404. Its Rust `Cargo.toml` was inspected instead.
No transitive dependency audit or executable reference test ran.

## Required fixture matrix

| Fixture | AX | Scoped capture | Input | Reason |
|---|---|---|---|---|
| GTK | Not verified | Not verified | Not verified | No disposable fixture or trusted approval flow exists |
| Qt | Not verified | Not verified | Not verified | No disposable fixture or trusted approval flow exists |
| Chromium | Not verified | Not verified | Not verified | No disposable fixture or trusted approval flow exists |
| Terminal | Not verified | Not verified | Not verified | No disposable fixture or trusted approval flow exists |
| XWayland | Not verified | Not verified | Not verified | An installed server does not prove fixture support |

## Decisions and unblock conditions

Use fixed, validated `swaymsg`, `grim`, and `wtype` calls for the first prototype.
Keep the current work read-only. Do not treat this workflow request as an action-bound desktop approval.
Do not capture the whole desktop to work around unavailable window-scoped capture.
Do not copy reference code before the dependency and notice review.

The Phase 0 gate remains closed under spec section 16.
It needs an approved disposable fixture environment and an input helper before live capture, targeting, input, and AX validation.
The trusted authorization, privacy, and cleanup gates must precede any private capture or real-desktop mutation.
Contract-only work and path completion do not need those live operations.

CU-00 remains unchecked. Missing-service, denied-consent dispatch counters, five fixture runs, and stalled-probe injection still need verification.
The successful version probe is not evidence for those cases.
