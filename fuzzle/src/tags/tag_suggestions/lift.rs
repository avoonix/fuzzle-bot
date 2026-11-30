use std::collections::HashMap;

use crate::util::Emoji;

use super::ScoredTagSuggestion;

const MIN_COUNT: i64 = 10;
const MAX_SUGGESTIONS: usize = 30;

#[derive(Debug)]
pub struct EmojiTagLift {
    tags_for_emoji: HashMap<Emoji, Vec<ScoredTagSuggestion>>,
    emojis_for_tag: HashMap<String, Vec<ScoredTagSuggestion<Emoji>>>,
}

impl EmojiTagLift {
    #[tracing::instrument(skip(pairs))]
    pub fn generate(pairs: Vec<(Emoji, String, i64)>) -> Self {
        let mut emoji_totals: HashMap<Emoji, i64> = HashMap::new();
        let mut tag_totals: HashMap<String, i64> = HashMap::new();
        for (emoji, tag, count) in &pairs {
            *emoji_totals.entry(emoji.clone()).or_default() += count;
            *tag_totals.entry(tag.clone()).or_default() += count;
        }
        let total = emoji_totals.values().sum::<i64>() as f64;

        let mut tags_for_emoji: HashMap<Emoji, Vec<(String, f64, i64)>> = HashMap::new();
        let mut emojis_for_tag: HashMap<String, Vec<(Emoji, f64, i64)>> = HashMap::new();
        for (emoji, tag, count) in pairs {
            if count < MIN_COUNT {
                continue;
            }
            let lift = count as f64 * total
                / (emoji_totals[&emoji] as f64 * tag_totals[&tag] as f64);
            tags_for_emoji
                .entry(emoji.clone())
                .or_default()
                .push((tag.clone(), lift, count));
            emojis_for_tag.entry(tag).or_default().push((emoji, lift, count));
        }

        Self {
            tags_for_emoji: tags_for_emoji.into_iter().map(|(k, v)| (k, top(v))).collect(),
            emojis_for_tag: emojis_for_tag.into_iter().map(|(k, v)| (k, top(v))).collect(),
        }
    }

    pub fn tags_for_emoji(&self, emoji: &Emoji) -> Vec<ScoredTagSuggestion> {
        self.tags_for_emoji.get(emoji).cloned().unwrap_or_default()
    }

    pub fn emojis_for_tag(&self, tag: &str) -> Vec<ScoredTagSuggestion<Emoji>> {
        self.emojis_for_tag.get(tag).cloned().unwrap_or_default()
    }
}

fn top<T>(mut list: Vec<(T, f64, i64)>) -> Vec<ScoredTagSuggestion<T>> {
    list.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.2.cmp(&a.2)));
    list.into_iter()
        .take(MAX_SUGGESTIONS)
        .map(|(tag, score, _)| ScoredTagSuggestion { tag, score })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emoji(e: &str) -> Emoji {
        Emoji::new_from_string_single(e)
    }

    #[test]
    fn ranks_by_lift_and_skips_rare_pairs() {
        let lift = EmojiTagLift::generate(vec![
            (emoji("🦊"), "fox".to_string(), 40),
            (emoji("🦊"), "solo".to_string(), 20),
            (emoji("🐺"), "wolf".to_string(), 40),
            (emoji("🐺"), "solo".to_string(), 80),
            (emoji("🐺"), "fox".to_string(), 9),
        ]);

        let tags = lift.tags_for_emoji(&emoji("🦊"));
        assert_eq!(tags.iter().map(|t| t.tag.as_str()).collect::<Vec<_>>(), ["fox", "solo"]);
        assert!((tags[0].score - 40.0 * 189.0 / (60.0 * 49.0)).abs() < 1e-9);

        let emojis = lift.emojis_for_tag("fox");
        assert_eq!(emojis.len(), 1);
        assert_eq!(emojis[0].tag, emoji("🦊"));
        assert!(lift.tags_for_emoji(&emoji("🐱")).is_empty());
    }
}
