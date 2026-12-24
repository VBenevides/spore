# Deterministic secret redaction

Spore filters known secret values before sending textual model request content or displaying command and job results. Matching does not depend on an LLM. The replacement text is always `[SECRET REDACTED]`.

Masking guards against accidental leaks only. It is not a security boundary.

The filter supplements sandbox isolation and path denials. It does not change tool permissions, grant read receipts, or make an unsafe command safe.

## Discovery

The server collects values from these sources:

- Its process environment.
- `.env` and `.env.*` files below the selected workspace, including nested repositories.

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

Empty values are ignored. Nonempty short values are not exempt, so common values can cause broad redaction. Matching values is case-sensitive, even though matching names is not.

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
| Visited directory entries | 200,000 |
| Directory nesting | 32 levels below the workspace |
| Dotenv files | 256 |
| One dotenv file | 256 KiB |
| Total dotenv input | 4 MiB |
| One sensitive value | 32 KiB |
| Retained distinct values | 4,096 |
| Total distinct literal-pattern bytes | 8 MiB |
| Compiled matcher size limit | 128 MiB |

Other unreadable, malformed, non-UTF-8, or oversized discovery input stops the scan. The text is then kept and sent, to the screen and to the model. Spore still masks the values that it already knows, including those read before the failure. Other secrets are not masked. The server prints one warning for each new error, with the path when there is one. Errors do not include secret values.

## Limits of the protection

This is known-value egress filtering, not at-rest sanitization. Session journals, raw captures, process environments, and repository files are not rewritten. Keep local state private and protect raw artifacts.

Only recognized source names and observed values are covered. Unknown encodings, arbitrary transformations, image or binary content, and fragments that never contain a complete known pattern are not guaranteed to match. For example, this is not a general defense against reconstructing a value from separately printed fragments.

Do not use redaction as permission to expose credentials to untrusted code or remote systems. Keep sandbox masks, guard denials, and normal credential hygiene in place.
