//! Display-only request-timer text shared by the live client and archive
//! reads, so the two never disagree about a finished interaction.

/// Tokens attributed to one finished request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TimerTokens {
    /// Model output tokens. Tool results are never counted.
    pub output_tokens: u64,
    /// Signed change in the measured context size over the request. Zero when
    /// either end of the measurement is unknown.
    pub context_delta: i64,
}

/// `12`, `1.2k`, `15k`, `1.5M`, `1.2B`: the single token-compaction rule for the UI.
pub fn compact_tokens(value: u64) -> String {
    if value >= 1_000_000_000 {
        if value.is_multiple_of(1_000_000_000) {
            format!("{}B", value / 1_000_000_000)
        } else {
            format!("{:.1}B", value as f64 / 1_000_000_000.0)
        }
    } else if value >= 1_000_000 {
        if value.is_multiple_of(1_000_000) {
            format!("{}M", value / 1_000_000)
        } else {
            format!("{:.1}M", value as f64 / 1_000_000.0)
        }
    } else if value >= 1_000 {
        if value.is_multiple_of(1_000) {
            format!("{}k", value / 1_000)
        } else {
            format!("{:.1}k", value as f64 / 1_000.0)
        }
    } else {
        value.to_string()
    }
}

/// `00h 01m 45s`.
pub fn format_elapsed(elapsed_ms: u64) -> String {
    let seconds = elapsed_ms / 1000;
    format!(
        "{:02}h {:02}m {:02}s",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn signed(value: i64) -> String {
    match value {
        0 => "0".into(),
        value if value < 0 => format!("-{}", compact_tokens(value.unsigned_abs())),
        value => format!("+{}", compact_tokens(value as u64)),
    }
}

impl TimerTokens {
    /// `1.2k output tokens (+12.3k context tokens)`, or `None` when the request
    /// reported nothing worth showing.
    pub fn summary(self) -> Option<String> {
        let mut parts = Vec::new();
        if self.output_tokens > 0 {
            parts.push(format!(
                "{} output tokens",
                compact_tokens(self.output_tokens)
            ));
        }
        if self.context_delta != 0 {
            parts.push(format!("({} context tokens)", signed(self.context_delta)));
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

/// One-line timer body: `Elapsed - HHh MMm SSs` plus any measured tokens.
pub fn body(elapsed_ms: u64, tokens: TimerTokens) -> String {
    let elapsed = format!("Elapsed - {}", format_elapsed(elapsed_ms));
    match tokens.summary() {
        Some(summary) => format!("{elapsed} · {summary}"),
        None => elapsed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_tokens_keeps_one_decimal_above_a_thousand() {
        assert_eq!(compact_tokens(0), "0");
        assert_eq!(compact_tokens(999), "999");
        assert_eq!(compact_tokens(1_234), "1.2k");
        assert_eq!(compact_tokens(15_000), "15k");
        assert_eq!(compact_tokens(1_500_000), "1.5M");
        assert_eq!(compact_tokens(2_000_000), "2M");
        assert_eq!(compact_tokens(1_200_000_000), "1.2B");
        assert_eq!(compact_tokens(2_000_000_000), "2B");
    }

    #[test]
    fn elapsed_never_invents_sub_second_precision() {
        assert_eq!(format_elapsed(0), "00h 00m 00s");
        assert_eq!(format_elapsed(999), "00h 00m 00s");
        assert_eq!(format_elapsed(3_661_999), "01h 01m 01s");
    }

    #[test]
    fn summary_covers_output_context_and_missing_reports() {
        assert_eq!(TimerTokens::default().summary(), None);
        assert_eq!(
            TimerTokens {
                output_tokens: 1_234,
                context_delta: 12_300,
            }
            .summary()
            .as_deref(),
            Some("1.2k output tokens (+12.3k context tokens)")
        );
        assert_eq!(
            TimerTokens {
                output_tokens: 900,
                context_delta: -4_100,
            }
            .summary()
            .as_deref(),
            Some("900 output tokens (-4.1k context tokens)")
        );
        assert_eq!(
            TimerTokens {
                output_tokens: 12,
                context_delta: 0,
            }
            .summary()
            .as_deref(),
            Some("12 output tokens")
        );
    }

    #[test]
    fn body_appends_tokens_only_when_a_request_reported_them() {
        assert_eq!(
            body(105_000, TimerTokens::default()),
            "Elapsed - 00h 01m 45s"
        );
        assert_eq!(
            body(
                105_000,
                TimerTokens {
                    output_tokens: 2_400,
                    context_delta: 18_000,
                }
            ),
            "Elapsed - 00h 01m 45s · 2.4k output tokens (+18k context tokens)"
        );
    }
}
