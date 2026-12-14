use std::ops::Range;

use clipboardx_model::{ClipKind, ClipSummary, FilterTab, SmartSubtype};
use clipboardx_storage::SearchCandidate;
use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use regex::Regex;

/// Structured search query extracted from raw user search bar input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuery {
    pub type_filter: Option<FilterTab>,
    pub app_filter: Option<String>,
    pub regex_pattern: Option<String>,
    pub free_text: String,
}

impl ParsedQuery {
    /// Returns whether the user entered any active search keyword, regex, or filter prefix.
    pub fn has_filters(&self) -> bool {
        self.type_filter.is_some()
            || self.app_filter.is_some()
            || self.regex_pattern.is_some()
            || !self.free_text.is_empty()
    }
}

/// Parses optional search prefixes (`type:image`, `app:editor`, `/regex/`) out of `raw`.
pub fn parse_query(raw: &str) -> ParsedQuery {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('/') && trimmed.ends_with('/') {
        return ParsedQuery {
            type_filter: None,
            app_filter: None,
            regex_pattern: Some(trimmed[1..trimmed.len() - 1].to_owned()),
            free_text: String::new(),
        };
    }

    let mut type_filter = None;
    let mut app_filter = None;
    let mut free_tokens = Vec::new();

    for token in trimmed.split_whitespace() {
        if let Some(val) = token.strip_prefix("type:") {
            match val.to_ascii_lowercase().as_str() {
                "text" => type_filter = Some(FilterTab::Text),
                "image" | "img" => type_filter = Some(FilterTab::Image),
                "code" | "json" | "jwt" => type_filter = Some(FilterTab::Code),
                "color" | "hex" => type_filter = Some(FilterTab::Color),
                "files" | "file" | "dir" => type_filter = Some(FilterTab::Files),
                "favorites" | "favorite" | "fav" | "star" | "starred" => {
                    type_filter = Some(FilterTab::Favorites)
                }
                _ => free_tokens.push(token),
            }
        } else if let Some(val) = token.strip_prefix("app:")
            && !val.is_empty()
        {
            app_filter = Some(val.to_lowercase());
        } else {
            free_tokens.push(token);
        }
    }

    ParsedQuery {
        type_filter,
        app_filter,
        regex_pattern: None,
        free_text: free_tokens.join(" "),
    }
}

/// Evaluates full search candidates (including complete `search_text` and `pinyin_index`),
/// ranking exact/alias/pinyin/deep-text/fuzzy hits and extracting `match_snippet` when a match
/// occurs beyond the 240-character preview prefix.
pub fn filter_and_rank_candidates(
    candidates: Vec<SearchCandidate>,
    parsed: &ParsedQuery,
) -> Vec<ClipSummary> {
    let regex = parsed
        .regex_pattern
        .as_deref()
        .and_then(|pat| Regex::new(pat).ok());
    if parsed.regex_pattern.is_some() && regex.is_none() {
        return Vec::new();
    }

    let mut filtered: Vec<SearchCandidate> = candidates
        .into_iter()
        .filter_map(|mut cand| {
            if let Some(tab) = parsed.type_filter
                && !matches_filter_tab(&cand.summary, tab)
            {
                return None;
            }
            if let Some(app_sub) = &parsed.app_filter {
                let matches_app = cand
                    .summary
                    .source_app_name
                    .as_deref()
                    .is_some_and(|name| name.to_lowercase().contains(app_sub));
                if !matches_app {
                    return None;
                }
            }
            if let Some(re) = &regex {
                let in_alias = re.is_match(&cand.summary.alias);
                let in_preview = re.is_match(&cand.summary.preview_text);
                let in_ocr = re.is_match(&cand.summary.ocr_text);
                if in_alias || in_preview || in_ocr {
                    return Some(cand);
                }
                if let Some(mat) = re.find(&cand.search_text) {
                    cand.summary.match_snippet = Some(extract_byte_window_snippet(
                        &cand.search_text,
                        mat.start(),
                        mat.end(),
                    ));
                    return Some(cand);
                }
                return None;
            }
            Some(cand)
        })
        .collect();

    if parsed.free_text.is_empty() {
        return filtered.into_iter().map(|c| c.summary).collect();
    }

    let tokens_lower: Vec<String> = parsed
        .free_text
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase)
        .collect();

    let mut matcher = Matcher::new(Config::DEFAULT);
    let pattern = Pattern::new(
        &parsed.free_text,
        CaseMatching::Ignore,
        Normalization::Smart,
        AtomKind::Fuzzy,
    );
    let min_fuzzy_only_score = (parsed.free_text.chars().count() as i64 * 18).max(32);

    let mut buf = Vec::new();
    let mut scored: Vec<(i64, ClipSummary)> = filtered
        .drain(..)
        .filter_map(|mut cand| {
            let alias_l = cand.summary.alias.to_lowercase();
            let preview_l = cand.summary.preview_text.to_lowercase();
            let full_l = cand.search_text.to_lowercase();
            let pinyin_l = cand.pinyin_index.to_lowercase();
            let ocr_l = cand.summary.ocr_text.to_lowercase();
            let app_l = cand
                .summary
                .source_app_name
                .as_deref()
                .unwrap_or("")
                .to_lowercase();

            let mut all_tokens_direct = true;
            let mut any_alias = false;
            let mut any_preview = false;
            let mut any_deep = false;
            let mut any_pinyin = false;
            let mut any_ocr = false;
            let mut deep_token: Option<&str> = None;

            for tok in &tokens_lower {
                let hit_alias = !alias_l.is_empty() && alias_l.contains(tok);
                let hit_preview = preview_l.contains(tok);
                let hit_full = full_l.contains(tok);
                let hit_pinyin = !pinyin_l.is_empty() && pinyin_l.contains(tok);
                let hit_ocr = !ocr_l.is_empty() && ocr_l.contains(tok);
                let hit_app = !app_l.is_empty() && app_l.contains(tok);

                if !(hit_alias || hit_preview || hit_full || hit_pinyin || hit_ocr || hit_app) {
                    all_tokens_direct = false;
                    break;
                }
                any_alias |= hit_alias;
                any_preview |= hit_preview;
                if hit_full && !hit_preview {
                    any_deep = true;
                    if deep_token.is_none() {
                        deep_token = Some(tok.as_str());
                    }
                }
                any_pinyin |= hit_pinyin;
                any_ocr |= hit_ocr;
            }

            let haystack = format!(
                "{} {} {} {} {}",
                cand.summary.alias,
                cand.summary.preview_text,
                cand.pinyin_index,
                cand.summary.ocr_text,
                cand.summary.source_app_name.as_deref().unwrap_or("")
            );
            let fuzzy_score = pattern
                .score(Utf32Str::new(&haystack, &mut buf), &mut matcher)
                .map(i64::from);

            let base_score = if all_tokens_direct {
                let mut s = fuzzy_score.unwrap_or(80);
                if any_alias {
                    s += 2_400;
                }
                if any_preview {
                    s += 900;
                } else if any_deep {
                    s += 720;
                    if let Some(tok) = deep_token {
                        cand.summary.match_snippet =
                            find_case_insensitive_snippet(&cand.search_text, tok);
                    }
                }
                if any_pinyin {
                    s += 680;
                }
                if any_ocr {
                    s += 620;
                    if !any_preview && cand.summary.match_snippet.is_none() {
                        cand.summary.match_snippet =
                            find_case_insensitive_snippet(&cand.summary.ocr_text, &tokens_lower[0]);
                    }
                }
                s
            } else {
                let fs = fuzzy_score?;
                if fs < min_fuzzy_only_score {
                    return None;
                }
                fs
            };

            Some((base_score, cand.summary))
        })
        .collect();

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.updated_at_ms.cmp(&a.1.updated_at_ms))
    });
    scored.into_iter().map(|(_, item)| item).collect()
}

/// Computes strictly ordered, non-overlapping UTF-8 byte ranges in `text` matching `raw_query`
/// (supports `/regex/` and multi-token case-insensitive free text) for UI highlight spans.
pub fn highlight_match_ranges(text: &str, raw_query: &str) -> Vec<Range<usize>> {
    if text.is_empty() || raw_query.trim().is_empty() {
        return Vec::new();
    }
    let parsed = parse_query(raw_query);
    let mut raw_ranges = Vec::new();

    if let Some(pat) = &parsed.regex_pattern {
        if let Ok(re) = Regex::new(pat) {
            for mat in re.find_iter(text) {
                if mat.start() < mat.end() {
                    raw_ranges.push(mat.start()..mat.end());
                }
            }
        }
        return merge_ranges(raw_ranges);
    }

    let tokens: Vec<&str> = parsed
        .free_text
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return Vec::new();
    }

    let char_offsets: Vec<(usize, char)> = text.char_indices().collect();
    let lower_chars: Vec<char> = char_offsets
        .iter()
        .map(|(_, c)| c.to_lowercase().next().unwrap_or(*c))
        .collect();

    for tok in tokens {
        let needle: Vec<char> = tok
            .chars()
            .map(|c| c.to_lowercase().next().unwrap_or(c))
            .collect();
        let n_len = needle.len();
        if n_len == 0 || n_len > lower_chars.len() {
            continue;
        }
        let mut idx = 0;
        while idx + n_len <= lower_chars.len() {
            if lower_chars[idx..idx + n_len] == needle[..] {
                let byte_start = char_offsets[idx].0;
                let byte_end = if idx + n_len < char_offsets.len() {
                    char_offsets[idx + n_len].0
                } else {
                    text.len()
                };
                if byte_start < byte_end {
                    raw_ranges.push(byte_start..byte_end);
                }
                idx += n_len;
            } else {
                idx += 1;
            }
        }
    }

    merge_ranges(raw_ranges)
}

fn merge_ranges(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    if ranges.is_empty() {
        return ranges;
    }
    ranges.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| a.end.cmp(&b.end)));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(last) = merged.last_mut()
            && r.start <= last.end
        {
            last.end = last.end.max(r.end);
        } else {
            merged.push(r);
        }
    }
    merged
}

fn find_case_insensitive_snippet(haystack: &str, needle_lower: &str) -> Option<String> {
    let ranges = highlight_match_ranges(haystack, needle_lower);
    let first = ranges.first()?;
    Some(extract_byte_window_snippet(
        haystack,
        first.start,
        first.end,
    ))
}

fn extract_byte_window_snippet(text: &str, match_start: usize, match_end: usize) -> String {
    let before = text[..match_start]
        .chars()
        .rev()
        .take(24)
        .collect::<Vec<_>>();
    let prefix_truncated = text[..match_start].chars().count() > 24;
    let prefix: String = before.into_iter().rev().collect();

    let matched = &text[match_start..match_end];
    let after: String = text[match_end..].chars().take(36).collect();
    let suffix_truncated = text[match_end..].chars().count() > 36;

    let mut out = String::new();
    if prefix_truncated {
        out.push('…');
    }
    out.push_str(prefix.trim_start());
    out.push_str(matched);
    out.push_str(after.trim_end());
    if suffix_truncated {
        out.push('…');
    }
    out.replace(['\r', '\n'], " ")
}

fn matches_filter_tab(item: &ClipSummary, tab: FilterTab) -> bool {
    match tab {
        FilterTab::All => true,
        FilterTab::Text => matches!(item.kind, ClipKind::Text | ClipKind::RichText),
        FilterTab::Image => item.kind == ClipKind::Image,
        FilterTab::Code => matches!(
            item.subtype,
            SmartSubtype::Code | SmartSubtype::Json | SmartSubtype::Jwt
        ),
        FilterTab::Color => item.subtype == SmartSubtype::Color,
        FilterTab::Files => item.kind == ClipKind::Files,
        FilterTab::Favorites => item.is_pinned,
    }
}

#[cfg(test)]
mod tests {
    use clipboardx_model::ClipItemId;

    use super::*;

    fn sample_candidate(id: i64, preview: &str, full: &str, pinyin: &str) -> SearchCandidate {
        SearchCandidate {
            summary: ClipSummary {
                id: ClipItemId(id),
                content_hash: format!("h{id}"),
                kind: ClipKind::Text,
                subtype: SmartSubtype::Plain,
                detected_lang: None,
                preview_text: preview.to_owned(),
                alias: String::new(),
                ocr_text: String::new(),
                thumb_ref: None,
                source_app_name: Some("Editor".to_owned()),
                is_pinned: false,
                group_id: None,
                use_count: 1,
                byte_size: full.len() as u64,
                meta_json: "{}".to_owned(),
                created_at_ms: id,
                updated_at_ms: id,
                match_snippet: None,
            },
            search_text: full.to_owned(),
            pinyin_index: pinyin.to_owned(),
        }
    }

    #[test]
    fn parses_type_app_and_regex_queries() {
        let q1 = parse_query("type:image app:browser banner");
        assert_eq!(q1.type_filter, Some(FilterTab::Image));
        assert_eq!(q1.app_filter.as_deref(), Some("browser"));
        assert_eq!(q1.free_text, "banner");

        let q2 = parse_query("/^#[0-9a-fA-F]{6}$/");
        assert_eq!(q2.regex_pattern.as_deref(), Some("^#[0-9a-fA-F]{6}$"));
        assert!(q2.free_text.is_empty());

        for alias in [
            "type:favorites",
            "type:favorite",
            "type:fav",
            "type:star",
            "type:starred",
        ] {
            let q_fav = parse_query(alias);
            assert_eq!(q_fav.type_filter, Some(FilterTab::Favorites));
            assert!(q_fav.has_filters());
        }
        assert!(!parse_query("   ").has_filters());
    }

    #[test]
    fn retains_pinyin_matches_and_deep_full_text_matches_beyond_240_chars() {
        let c_pinyin = sample_candidate(
            1,
            "跨平台离线剪贴板",
            "跨平台离线剪贴板",
            "kptlxjtb kuapingtailixianjiantieban",
        );
        let long_prefix = "a".repeat(320);
        let full_long = format!("{long_prefix} NEEDLE_DEEP_TOKEN_42 trailing context");
        let c_deep = sample_candidate(2, &long_prefix[..240], &full_long, "");
        let c_noise = sample_candidate(
            3,
            "completely unrelated line",
            "completely unrelated line",
            "",
        );

        // 1. Pinyin initials search must retain Chinese entry instead of dropping it
        let res_py = filter_and_rank_candidates(
            vec![c_pinyin.clone(), c_noise.clone()],
            &parse_query("jtb"),
        );
        assert_eq!(res_py.len(), 1);
        assert_eq!(res_py[0].id, ClipItemId(1));

        // 2. Deep full-text search (>240 chars) must match and populate `match_snippet`
        let res_deep = filter_and_rank_candidates(
            vec![c_deep.clone(), c_noise],
            &parse_query("needle_deep_token_42"),
        );
        assert_eq!(res_deep.len(), 1);
        assert_eq!(res_deep[0].id, ClipItemId(2));
        assert!(
            res_deep[0]
                .match_snippet
                .as_deref()
                .is_some_and(|s| s.contains("NEEDLE_DEEP_TOKEN_42"))
        );

        // 3. Regex search scans full `search_text`
        let res_re = filter_and_rank_candidates(vec![c_deep], &parse_query("/DEEP_TOKEN_\\d+/"));
        assert_eq!(res_re.len(), 1);
    }

    #[test]
    fn highlight_ranges_respect_utf8_boundaries_and_merge_overlaps() {
        let text = "中文 Rust 剪贴板 RUST 测试";
        let ranges = highlight_match_ranges(text, "rust 剪贴");
        assert_eq!(ranges.len(), 3);
        for r in &ranges {
            assert!(text.is_char_boundary(r.start));
            assert!(text.is_char_boundary(r.end));
        }
        assert_eq!(&text[ranges[0].clone()], "Rust");
        assert_eq!(&text[ranges[1].clone()], "剪贴");
        assert_eq!(&text[ranges[2].clone()], "RUST");
    }
}
