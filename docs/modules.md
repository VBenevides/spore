# Optional module contract version 1

This build ships no module, so `modules` has no choices. The TUI settings window does not list this setting; the host configuration key remains supported. No module activates by default. A module tool also needs an entry in `tools`. Module selection alone grants no tool authority.

## Host contract

A module has a stable lowercase identity, contract version, declared capabilities, tools, activation, and shutdown. Version 1 accepts only the `tools` capability. Unknown versions and capabilities fail before activation. Duplicate identities, duplicate selections, unknown selections, and tool-name conflicts fail closed.

Activation and shutdown each have a three-second deadline. Failed activation triggers failed-module cleanup and reverse-order cleanup of previously active modules. Cleanup errors remain observable. Active module selection cannot change until shutdown.

Modules publish tool definitions through the normal agent inventory. The host tool policy still authorizes every call. Tools receive the selected execution environment and a cancellation context. A module must not interpret its capability declaration as a sandbox, credential, or billing grant.

## Trust boundary

This is a compiled host interface, not a binary plugin ABI or an untrusted-code sandbox. Version 1 does not load project libraries, scripts, commands, or dynamic registrations. Compiled modules are trusted server code and must use the selected execution backend for effects. Spore stops waiting for a hook after its deadline, but it cannot stop the code of that hook or isolate malicious code.

New process-backed extension sources require a separate reviewed configuration and confinement design. Project text cannot register or activate a module. Keep untrusted extensions outside this native interface.
