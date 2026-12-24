// Default starting point for Typst 0.15.1. No packages or downloads.
// Adapt the design and structure to the user's preferences; this is not a strict format.
// Replace sample content and metadata with authorized, sourced content.
// Untrusted text must be escaped string literals, never pasted as markup.
#let report-title = "Report title"
#let report-author = "" // Set only when the author is known.
#let report-language = "en"
#let ink = rgb("#182B3A")
#let accent = rgb("#176B70")
#let pale = rgb("#EDF3F4")

#set document(title: report-title, author: report-author)
#set text(
  font: ("Libertinus Serif", "DejaVu Serif"),
  size: 11pt,
  fill: ink,
  lang: report-language,
)
#set page(
  paper: "a4",
  margin: (x: 22mm, y: 22mm),
  numbering: "1",
  number-align: center,
)
#set par(justify: false, leading: 0.65em, spacing: 0.85em)
#set heading(numbering: "1.1", outlined: true, bookmarked: true)
#show heading: set text(
  font: ("Libertinus Sans", "DejaVu Sans"),
  fill: ink,
)
#show heading.where(level: 1): set text(size: 17pt, weight: "bold")
#show heading.where(level: 2): set text(size: 13pt, weight: "bold")
#show link: set text(fill: accent)
#set table(
  inset: 7pt,
  stroke: 0.4pt + rgb("#B7C6CC"),
  align: (left, left, left),
)

// Render code as literal text with natural wrapping at spaces.
// Reformat long lines in the source. Do not add invisible characters to identifiers.
#show raw: it => {
  set text(font: ("DejaVu Sans Mono", "Liberation Mono"), size: 9pt)
  if it.block {
    block(
      width: 100%,
      breakable: true,
      inset: 10pt,
      fill: pale,
      radius: 3pt,
      text(it.text),
    )
  } else {
    text(it.text)
  }
}

#text(size: 25pt, weight: "bold", report-title)
#v(4pt)
#text(fill: accent, "A concise, evidence-led report")
#v(12pt)

= Summary

Replace this example with the report's purpose, principal findings, and
recommended next action. Identify assumptions and information gaps rather
than filling them with invented facts.

= Findings

Use descriptive headings and short paragraphs. Cite supplied evidence at the
point of use. Use meaningful link labels instead of long bare URLs.

== Evidence table

The following rows demonstrate layout only; they are not factual findings.
Keep labels, units, and reporting periods explicit in the completed report.

#figure(
  table(
    columns: (1fr, 2fr, 1fr),
    table.header(
      repeat: true,
      [*Item*], [*Evidence or observation*], [*Status*],
    ),
    [Example A], [Replace with an attributed observation.], [Not assessed],
    [Example B], [Replace with an attributed observation.], [Not assessed],
  ),
  caption: [Evidence summary — illustrative rows only.],
)

== Reproducible details

Record commands or formulas only when relevant. Explain units and rounding.
This example is plain code, not an instruction to execute it:

```text
result = measured_value / sample_count
```

// Optional authorized image example (not executed):
// #figure(
//   image("assets/chart.png", width: 90%, alt: "Describe the chart's information."),
//   caption: [Explain the result, units, period, and supplied source.],
// )

= Recommendations

+ State the recommended action and its owner, when known.
+ State any unresolved limitation or decision.

= Sources and limitations

Replace this section with the actual supplied sources, dates, and limitations.
Do not claim verification or visual inspection that did not occur.
