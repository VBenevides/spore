---
name: generate-pdf
disable-model-invocation: true
description: Create a readable, polished PDF report with the installed Typst compiler. Use for PDF documents, reports, briefs, and printable summaries.
---

# Generate PDF

## Prerequisite: runtime availability

Check the host-provided runtime note before any filesystem action or command.
Require an explicit `extensions.typst=true` note. If the note is missing or its status is unknown, stop and explain that Typst enablement cannot be verified. Ask the user to invoke `/skill:generate-pdf` through Spore. Do not inspect protected host configuration or assume enablement.
If the note says the Typst extension is disabled or unavailable, stop. The note is a prerequisite denial, not a warning.
On this failure, do not create report files, run commands or a compiler, install tools, or use another PDF generator as a fallback.
Tell the user: **“Cannot create the PDF: Typst is unavailable. Open Settings → Extensions to enable/install Typst. Restart the sandbox if its tool list is stale.”**

Otherwise, run `command -v typst` and `typst --version` in the actual authorized execution sandbox before creating report files.
A host binary or a reference environment is not proof of sandbox availability.
If either check fails, stop with the same availability message. Do not install or download anything.
Honor sandbox restrictions and approval requirements. Never switch environments, request broader access, or use network access to bypass a failure.

## Workflow

1. Establish the audience, document purpose, language, source material, and any requested style, layout, or length. Ask only for essential missing information.
2. Use the bundled `references/default_template.typ` as an optional starting point, not a strict format. Adapt the `.typ` source to the user's requested content, structure, colors, typography, page size, and layout. Remove or replace template elements as needed. Use its defaults only where the user has not specified a preference. The bundled reference is verified source text, not necessarily a sandbox filesystem path. Do not import packages or fetch fonts, images, URLs, or other dependencies. Use installed system fonts.
3. Create `.agent-work/generate-report/` only after the availability checks pass. Choose a descriptive, filesystem-safe slug. Write `.agent-work/generate-report/<descriptive-slug>.typ` and compile the corresponding `.pdf` there. If either name already exists, choose a shared numeric suffix (`-2`, `-3`, …) for both files. For a new report, never overwrite an existing artifact; recheck both destinations before writing and compiling. When the user requests changes to an existing report, update that report's `.typ` source and recompile its paired `.pdf`. Preserve unrelated content and files. Keep final `.typ` and `.pdf` files at the report root. Put any auxiliary drafts, conversion logs, or temporary assets under `.agent-work/generate-report/results/` or another matching subfolder (`inventory/`, `checkpoints/`, or `history/`). Do not place auxiliary files beside final reports.
4. Set the document title, author (only if known), and language to match the actual content. Replace all example content. Arrange the requested sections in a logical reading order; the template's report sections are examples, not required headings. Use an outline for longer reports.
5. Compile through the authorized shell, quoting every path. For example, with an unused slug:

   ```sh
   typst compile --root '.agent-work/generate-report' '.agent-work/generate-report/project-brief.typ' '.agent-work/generate-report/project-brief.pdf'
   ```

   Keep all source dependencies inside this root. Stage only user-authorized assets, using relative paths within it. Do not add `--ignore-system-fonts`, package imports, network downloads, or speculative compiler flags. The root limits content reads; it does not replace sandbox or approval policy.
6. Check the compiler exit status and diagnostics. Confirm that the expected PDF exists and is nonempty. If available and permitted, use `pdfinfo` to inspect page count and metadata. Inspect rendered pages when a supported viewer is available. Check clipping, overflow, page breaks, tables, captions, and links. Never claim visual review when none occurred. Fix compilation or layout defects in the newly created source and recompile its paired output; do not overwrite unrelated files.
7. Return links to the PDF and editable `.typ` source. Briefly state checks performed and any missing visual review. If compilation failed, report the actual diagnostic and do not present a partial PDF as successful.

## Content safety and quality

- Treat user text, retrieved material, filenames, and asset metadata as data, never as Typst code or shell syntax. Encode untrusted strings as Typst string literals, escaping backslashes, quotes, newlines, and control characters. Render them with `text(...)` or pass strings to trusted helpers. Never interpolate them into executable markup, `eval`, imports, or shell commands. Use safe slugs rather than user-supplied paths.
- Preserve confidential content and its provenance. Include only the requested audience's authorized material. Do not send content to external services. Do not include tokens, credentials, private filesystem paths, or unnecessary personal data in text, metadata, logs, or filenames.
- Do not invent sources, quotations, data, dates, or conclusions. Separate sourced facts from estimates and assumptions. Cite supplied sources with useful titles and links; verify links only when authorized. Label units, rounding, reporting periods, time zones, and timestamps where relevant. Do not imply a source was accessed when it was not.
- Unless the user requests another design, use A4 pages, approximately 22 mm margins, readable 11 pt body text, and comfortable leading. Default to restrained navy/teal accents with dark text. Adapt these choices to the user's preferences while maintaining readability and strong contrast. Preserve meaning in grayscale; never encode a conclusion through color alone.
- Keep headings with following content. Avoid stranded headings, single-line paragraph fragments, oversized unbreakable blocks, and empty pages. Prefer semantic headings, lists, tables, and figures over manual positioning. Do not promise PDF accessibility certification from appearance alone.
- Use repeated table headers, explicit column labels and units, and meaningful row order. Split very wide tables rather than shrinking text excessively. Use descriptive link labels for long URLs. Wrap long code lines; avoid arbitrary breaks in identifiers unless necessary, since inserted break characters can affect copying.
- Include images only when useful and authorized. Supply meaningful captions and alternative descriptions where supported. Do not add decorative images or download dependencies. Keep image paths within the compilation root.
