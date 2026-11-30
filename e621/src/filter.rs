use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::{AliasRow, ImplicationRow, TagRow};

const KEPT_CATEGORIES: [i8; 5] = [0, 3, 4, 5, 8];
const CHARACTER: i8 = 4;
const EXCLUDED_TAGS: [&str; 3] = ["sticker", "telegram_sticker", "sticker_pack"];

#[derive(Debug, Clone, Copy)]
pub struct Cutoff {
    pub min_post_count: i64,
    pub min_post_count_character: i64,
}

#[derive(Debug, Default)]
pub struct Tags {
    pub tags: Vec<TagRow>,
    pub aliases: Vec<(String, String)>,
    pub implications: Vec<(String, String)>,
}

pub fn filter(
    tags: Vec<TagRow>,
    aliases: Vec<AliasRow>,
    implications: Vec<ImplicationRow>,
    cutoff: &Cutoff,
) -> Tags {
    let tags: Vec<TagRow> = tags
        .into_iter()
        .filter(|t| {
            KEPT_CATEGORIES.contains(&t.category)
                && t.post_count >= cutoff.min_post_count
                && (t.category != CHARACTER || t.post_count >= cutoff.min_post_count_character)
                && !EXCLUDED_TAGS.contains(&t.name.as_str())
        })
        .collect();
    let kept: HashSet<&str> = tags.iter().map(|t| t.name.as_str()).collect();

    let aliases: BTreeMap<String, String> = aliases
        .into_iter()
        .filter(|a| {
            a.status == "active"
                && kept.contains(a.consequent_name.as_str())
                && !kept.contains(a.antecedent_name.as_str())
        })
        .map(|a| (a.antecedent_name, a.consequent_name))
        .collect();

    let mut edges = BTreeSet::new();
    for row in implications.iter().filter(|i| i.status == "active") {
        if !kept.contains(row.antecedent_name.as_str()) {
            continue;
        }
        for implied in parse_pg_array(&row.descendant_names)
            .into_iter()
            .chain([row.consequent_name.clone()])
        {
            if kept.contains(implied.as_str()) && implied != row.antecedent_name {
                edges.insert((row.antecedent_name.clone(), implied));
            }
        }
    }

    Tags {
        tags,
        aliases: aliases.into_iter().collect(),
        implications: edges.into_iter().collect(),
    }
}

/// Postgres array text as in the exports, e.g. `{canid,canine,"a,b"}`.
fn parse_pg_array(text: &str) -> Vec<String> {
    let text = text.trim();
    let Some(inner) = text.strip_prefix('{').and_then(|t| t.strip_suffix('}')) else {
        return text.split_whitespace().map(str::to_owned).collect();
    };
    let mut items = vec![];
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' if quoted => current.extend(chars.next()),
            ',' if !quoted => items.push(std::mem::take(&mut current)),
            c => current.push(c),
        }
    }
    items.push(current);
    items.retain(|i| !i.is_empty());
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pg_array() {
        assert_eq!(parse_pg_array("{canid,canine,mammal}"), ["canid", "canine", "mammal"]);
        assert_eq!(parse_pg_array(r#"{a,"b,c","d\"e"}"#), ["a", "b,c", "d\"e"]);
        assert!(parse_pg_array("{}").is_empty());
        assert!(parse_pg_array("").is_empty());
    }
}
