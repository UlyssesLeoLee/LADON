//! Section-aware fingerprints for Markdown and .NEMA domain bodies.
use crate::crypto::digest;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Section { pub key: String, pub hash: String }

/// Detailed section information for diff display.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SectionDetail {
    pub key: String,
    pub hash: String,
    pub start_line: usize,
    pub end_line: usize,
}

fn is_header(line: &str, extension: &str) -> Option<String> {
    if matches!(extension, "nema" | "nemat") {
        let tail = line.strip_prefix(" \\")?;
        let tail = tail.trim_start_matches(|c| c == '?' || c == '>');
        let parts: Vec<_> = tail.split(' ').collect();
        if parts.len() == 2 && parts[0].parse::<u64>().is_ok() && parts[1].parse::<u64>().is_ok() {
            return Some(format!("DOMAIN:{}", parts[0]));
        }
    }
    if matches!(extension, "md" | "markdown") {
        let h = line.bytes().take_while(|v| *v == b'#').count();
        if (1..=6).contains(&h) && line.as_bytes().get(h) == Some(&b' ') {
            return Some(format!("H{}:{}", h, line[h+1..].trim()));
        }
    }
    None
}

pub fn section_hashes(bytes: &[u8], extension: &str) -> Vec<Section> {
    let content = String::from_utf8_lossy(bytes);
    let mut sections = Vec::<Section>::new();
    let mut current = "ROOT".to_string();
    let mut body = String::new();
    let mut counter = BTreeMap::<String, usize>::new();
    for line in content.lines() {
        if let Some(key) = is_header(line, extension) {
            sections.push(Section{key:current,hash:digest(body.as_bytes())});
            let n=counter.entry(key.clone()).or_insert(0); *n+=1;
            current=format!("{}#{}",key,n);
            body.clear();
        }
        body.push_str(line); body.push('\n');
    }
    sections.push(Section{key:current,hash:digest(body.as_bytes())});
    sections
}

/// Returns detailed section information including line ranges.
pub fn section_details(bytes: &[u8], extension: &str) -> Vec<SectionDetail> {
    let content = String::from_utf8_lossy(bytes);
    let mut sections = Vec::<SectionDetail>::new();
    let mut current = "ROOT".to_string();
    let mut body = String::new();
    let mut counter = BTreeMap::<String, usize>::new();
    let mut line_no = 0;
    let mut current_start = 1;
    for line in content.lines() {
        line_no += 1;
        if let Some(key) = is_header(line, extension) {
            sections.push(SectionDetail{
                key: current,
                hash: digest(body.as_bytes()),
                start_line: current_start,
                end_line: line_no,
            });
            let n=counter.entry(key.clone()).or_insert(0); *n+=1;
            current=format!("{}#{}",key,n);
            body.clear();
            current_start = line_no + 1;
        }
        body.push_str(line); body.push('\n');
    }
    sections.push(SectionDetail{
        key: current,
        hash: digest(body.as_bytes()),
        start_line: current_start,
        end_line: line_no.max(1),
    });
    sections
}

pub fn changed_sections(before: &[u8], after: &[u8], extension: &str) -> Vec<String> {
    let a: BTreeMap<_,_> = section_hashes(before,extension).into_iter().map(|s|(s.key,s.hash)).collect();
    let b: BTreeMap<_,_> = section_hashes(after,extension).into_iter().map(|s|(s.key,s.hash)).collect();
    let keys: BTreeSet<_>=a.keys().chain(b.keys()).cloned().collect();
    keys.into_iter().filter(|k|a.get(k)!=b.get(k)).collect()
}

/// Returns changed sections with their line ranges in both versions.
pub fn changed_sections_detailed(
    before: &[u8],
    after: &[u8],
    extension: &str,
) -> Vec<(String, Option<SectionDetail>, Option<SectionDetail>)> {
    let before_details: BTreeMap<_,_> = section_details(before, extension)
        .into_iter()
        .map(|s| (s.key.clone(), s))
        .collect();
    let after_details: BTreeMap<_,_> = section_details(after, extension)
        .into_iter()
        .map(|s| (s.key.clone(), s))
        .collect();
    let before_hashes: BTreeMap<_,_> = section_hashes(before, extension)
        .into_iter()
        .map(|s| (s.key, s.hash))
        .collect();
    let after_hashes: BTreeMap<_,_> = section_hashes(after, extension)
        .into_iter()
        .map(|s| (s.key, s.hash))
        .collect();
    let keys: BTreeSet<_> = before_hashes.keys().chain(after_hashes.keys()).cloned().collect();
    keys.into_iter()
        .filter(|k| before_hashes.get(k) != after_hashes.get(k))
        .map(|k| {
            let before_detail = before_details.get(&k).cloned();
            let after_detail = after_details.get(&k).cloned();
            (k, before_detail, after_detail)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn ut_diff_01_section_change_only() {
        let a=b"# A\nkeep\n# B\nold\n"; let b=b"# A\nkeep\n# B\nnew\n";
        assert_eq!(changed_sections(a,b,"md"),vec!["H1:B#1"]);
    }
    #[test] fn ut_diff_02_nema_domain_change_only() {
        let a=b" \\>1 1\nA A1\n \\>2 1\nB B1\n";
        let b=b" \\>1 1\nA A1\n \\>2 2\nB B2\n";
        assert_eq!(changed_sections(a,b,"nema"),vec!["DOMAIN:2#1"]);
    }
    #[test] fn ut_diff_03_no_change() {
        assert!(changed_sections(b"same",b"same","txt").is_empty());
    }
    #[test] fn ut_diff_04_section_details_with_line_ranges() {
        let content = b"# A\nkeep\n# B\nold\n";
        let details = section_details(content, "md");
        assert_eq!(details.len(), 3); // ROOT, H1:A#1, H1:B#1
        assert_eq!(details[0].key, "ROOT");
        assert_eq!(details[1].key, "H1:A#1");
        assert_eq!(details[2].key, "H1:B#1");
    }
    #[test] fn ut_diff_05_changed_sections_detailed() {
        let a = b"# A\nkeep\n# B\nold\n";
        let b = b"# A\nkeep\n# B\nnew\n";
        let changed = changed_sections_detailed(a, b, "md");
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].0, "H1:B#1");
        assert!(changed[0].1.is_some());
        assert!(changed[0].2.is_some());
    }
}
