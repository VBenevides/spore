# Deterministic secret redaction

Spore filters known secret values before sending textual model request content or displaying command and job results. Matching does not depend on an LLM. The replacement text is always `[SECRET REDACTED]`.

Masking guards against accidental leaks only. It is not a security boundary.

The filter supplements sandbox isolation and path denials. It does not change tool permissions, grant read receipts, or make an unsafe command safe.

## Discovery

The server collects values from these sources:

- Its process environment.
- Secret files below the workspace, the reference roots, and the writable roots, including nested repositories.
- The credential files of the home folder: `.aws/credentials`, `.cargo/credentials`, `.cargo/credentials.toml`, `.config/gcloud/application_default_credentials.json`, `.config/gh/hosts.yml`, `.config/pip/pip.conf`, `.docker/config.json`, `.git-credentials`, `.kube/config`, `.netrc`, `.npmrc`, `.pypirc`, and `.ssh/id_rsa`, `id_ed25519`, `id_ecdsa`.

Values join the list as files appear or change, and a known value stays until the server exits.

| Secret file | Collected |
| --- | --- |
| `.env`, `.env.*` | Every value. |
| `.env.example`, `.env.sample`, `.env.template`, `.env.dist` | Values with a sensitive name. The rest are placeholders. |
| `*.pem`, `id_rsa*`, `id_ed25519*`, `id_ecdsa*` | Each line of a private key block. Certificates and public keys are not collected. |
| `.npmrc`, `npmrc`, `.pypirc`, `pip.conf`, `pip.ini`, `credentials.toml`, `.aws/credentials`, `.cargo/credentials` | Every `name = value` line. |
| `.netrc`, `.git-credentials` | Passwords, account values, and tokens. |
| `.docker/config.json`, `application_default_credentials.json`, `.kube/config`, `gh/hosts.yml` | Every string value. |

A value without a sensitive name is left out when it is shorter than 8 bytes, such as `true` or `3000`, or when it is part of a scanned folder's path. Outside dotenv files, usernames, email addresses, and web addresses without a password are left out too.

Names are converted to lowercase ASCII after non-alphanumeric characters are removed. A name is sensitive when the normalized name contains any of these strings:

| Name fragment | Examples |
| --- | --- |
| `key` | `API_KEY`, `api-key`, `PRIVATE_KEY`, `ACCESS_KEY` |
| `secret` | `SECRET_VALUE`, `CLIENT_SECRET` |
| `token` | `ACCESS_TOKEN`, `GITHUB_TOKEN`, `BEARER_TOKEN` |
| `password`, `passwd`, `passphrase` | `DATABASE_PASSWORD`, `SSH_PASSPHRASE` |
| `credential` | `AWS_CREDENTIALS` |
| `authorization` | `HTTP_AUTHORIZATION` |
| `connectionstring` | `DATABASE_CONNECTION_STRING` |
| `databaseurl` | `DATABASE_URL` |
| `cookie` | `SESSION_COOKIE` |

Substring matching is deliberate. For example, `MONKEY` also contains `key` and its value is collected. `PWD` is not a secret-name fragment because it normally names the working directory.

Empty values are ignored. Spore also does not mask a value shorter than 3 bytes, a number shorter than 8 digits, or one of these setting words in any letter case: `none`, `null`, `nil`, `true`, `false`, `yes`, `off`, `undefined`, `unset`, `empty`, `enabled`, `disabled`, and `localhost`. A real password equal to one of these words is not masked. Other common values can still cause broad redaction. Matching values is case-sensitive, even though matching names is not.

Dotenv parsing supports `export`, comments, single and double quotes, multiline quoted values, and double-quoted escapes. It does not execute shell code, expand variable references, or load values into the process environment. Duplicate assignments contribute every sensitive value rather than selecting one winner.

## Replacement rules

For each collected value, Spore generates these literal patterns:

1. The original value.
2. Standard and URL-safe Base64, with and without padding.
3. The value with Unicode characters in reverse order, as with Python `value[::-1]`.
4. The value with one ASCII space between characters, such as `abc` becoming `a b c`.

A value of at least 8 bytes also gets these patterns:

5. The part of its Base64 form inside longer encoded text, at all three byte offsets and in both alphabets. This covers an encoded dotenv file or authorization header. A few characters at each edge can stay visible.
6. Lowercase and uppercase hex, contiguous or separated by colons or spaces.

Spore also decodes `%XX` sequences to find URL-encoded values. It ignores line breaks, plain or JSON-escaped, to find wrapped Base64. In both cases it replaces the matching span of the original text.

Spore does not cover double Base64, Base32, Base85, ROT13, split strings, or character codes.

JSON-escaped forms are included because tool output can contain JSON inside a text field. At each match position, the longest matching pattern wins. Replacement is one pass and does not repeatedly rewrite an existing redaction marker.

For example, a synthetic `API_KEY=abc` produces these replacements:

```text
abc   -> [SECRET REDACTED]
YWJj  -> [SECRET REDACTED]
cba   -> [SECRET REDACTED]
a b c -> [SECRET REDACTED]
```

Known values remain in application memory after their source file changes or disappears. A model-route change does not discard them. Detached applications inherit the caller's retained filter.

## Boundaries

The model boundary filters system text, message text, tool-call argument values, provider replay text, and tool descriptions and schema values. This applies to regular and slim, summaries, side questions, delegated requests, and API-proxy requests. Authentication headers and routing settings are not rewritten.

The protocol boundary filters display content, including tool results, shell output, `/exec`, and job results. Structural identities, routing metadata, client paths, image data, and numeric metadata remain unchanged. Repository files and tool arguments used for execution are not replaced with redacted text.

Discovery refreshes before model calls and full command/job results or RPC replies leave the server. Streaming notifications use the current dictionary rather than rescanning the repository for every token. Page reads from saved history also use it, so that a page change does not wait for a scan. Files created and removed entirely between discovery passes are not observed.

All users of one workspace in a server process share one filter. Each discovery pass lists the workspace again, but it does not read an unchanged dotenv file again. A file counts as unchanged when its device, inode, mode, length, modification time and change time are the same. Spore reads it again after 30 seconds in any case, and on every pass during the first second after a change. Callers that wait for discovery at the same time share one pass that starts after their requests.

## Filesystem and resource limits

Discovery uses directory-relative file descriptors and does not follow directory or file symlinks. It does not read FIFOs or devices. The private state directory is excluded.

Discovery also skips unpacked container images: `io.containerd.*` directories, and an `overlay2` directory that has an `l` child. Values in image files are not collected.

Discovery leaves out an entry that disappears during the scan. It also leaves out an unreadable entry that belongs to another user or has no permission bits, as in rootless container storage. Values in such entries are not collected.

Discovery currently requires Linux directory-descriptor access through `/proc/self/fd`. An unavailable descriptor filesystem counts as a failed scan.

These generated or internal directories are skipped: `.git`, `.spore`, `node_modules`, `target`, `.venv`, `venv`, and `__pycache__`. Files under skipped directories are not discovery sources. Tools do not gain access to a file merely because the host reads it for redaction.

An explicitly selected child workspace is scanned even when it is stored below private state. For example, this applies to an isolated delegated workspace.

| Limit | Value |
| --- | --- |
| Visited directory entries in each folder | 200,000 |
| Directory nesting | 32 levels below the workspace |
| Dotenv files | 256 |
| One dotenv file | 256 KiB |
| Total dotenv input | 4 MiB |
| One sensitive value | 32 KiB |
| Retained distinct values with a sensitive name | 4,096 |
| Other retained values | 2,048 and 64 KiB |
| Total distinct literal-pattern bytes | 8 MiB |
| Compiled matcher size limit | 128 MiB |

The dotenv limits apply to all scanned folders together. A secret file of another kind that cannot be read or is too large is left out. When there are more ordinary values than the limit, the values over it are not masked and the server warns.

Other unreadable, malformed, non-UTF-8, or oversized discovery input stops the scan. The text is then kept and sent, to the screen and to the model. Spore still masks the values that it already knows, including those read before the failure. Other secrets are not masked. The server prints one warning for each new error, with the path when there is one. Errors do not include secret values.

## Redaction diagnostics

An actual text replacement writes a value-free diagnostic to the server's standard error, using the existing diagnostics channel. For example:

```text
Secret redaction: rule_id=<random-id> source=dotenv value_bytes=3 match_bytes=3 form=literal
```

`rule_id` is random, not a hash or encoding of the secret. It stays the same across refreshes of one filter, including after a value changes or disappears, but is not stable across server restarts. `source` is the first recorded category for that value: `environment`, `dotenv`, `dotenv-template`, `credential-file`, or `private-key`. If several values produce the same pattern, a deterministic first matching rule supplies the diagnostic. `value_bytes` counts the retained value; `match_bytes` counts the matched source span. Key-name placeholders retained with their assignment count that whole assignment.

`form` identifies the matching representation: literal, reversed, spaced, Base64, embedded Base64, or hex, with alphabet/padding/case/separator suffixes where applicable. JSON escaping adds `+json-escaped`; percent decoding adds the prefix `url-encoded+`; wrapped Base64 adds `wrapped+`. Equivalent representations can share one pattern and therefore one label.

No values, hashes, variable names, paths, surrounding text, or request payloads are logged. Internal detection probes and existing redaction markers do not emit diagnostics. Each rule/form is reported once per filter lifetime; at most 128 entries and one limit notice are written. Replayed history and streaming cannot grow this set without bound. Filtering continues unchanged after the diagnostic limit or an output failure.

For a directly launched server, retain these diagnostics with `spore-server ... 2>redactions.log` using an owner-only file. The TUI receives them through its normal server diagnostics channel; redirecting the TUI's stderr does not necessarily capture its child's piped diagnostics. A diagnostic explains a matching rule but does not prove that the matched prose was a real credential or identify a unique source file. Do not disable masking or dump environment values to investigate a false positive.

## Limits of the protection

This is known-value egress filtering, not at-rest sanitization. Session journals, raw captures, process environments, and repository files are not rewritten. Keep local state private and protect raw artifacts.

Only recognized source names and observed values are covered. An ordinary value, such as a host name from a `.env` file, is also replaced where it appears in other text. Unknown encodings, arbitrary transformations, image or binary content, and fragments that never contain a complete known pattern are not guaranteed to match. For example, this is not a general defense against reconstructing a value from separately printed fragments.

Do not use redaction as permission to expose credentials to untrusted code or remote systems. Keep sandbox masks, guard denials, and normal credential hygiene in place.
