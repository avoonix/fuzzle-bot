mod bot;
mod parsers;

pub use bot::*;
use chrono::{Duration, NaiveDateTime, TimeDelta};
use db::StickerSetId;
use itertools::Itertools;
pub use parsers::*;
use regex::Regex;

pub fn group_by_time<T>(
    items: Vec<T>,
    created_at: impl Fn(&T) -> NaiveDateTime,
    label: impl Fn(NaiveDateTime) -> String,
) -> Option<(NaiveDateTime, Vec<(String, Vec<T>)>)> {
    let after = created_at(items.last()?);
    let groups = items
        .into_iter()
        .sorted_by_key(|item| created_at(item))
        .rev()
        .chunk_by(|item| label(created_at(item)))
        .into_iter()
        .map(|(label, items)| (label, items.collect_vec()))
        .collect_vec();
    Some((after, groups))
}

pub fn format_relative_time(time: NaiveDateTime, now: NaiveDateTime) -> String {
    let duration = now - time;

    if duration < TimeDelta::zero() {
        tracing::error!("unexpected future time {duration}");
        format!("in {} minutes", duration.num_minutes())
    } else if duration < Duration::minutes(1) {
        "less than a minute ago".to_string()
    } else if duration < Duration::minutes(5) {
        "a few minutes ago".to_string()
    } else if duration < Duration::hours(1) {
        format!("{} minutes ago", duration.num_minutes())
    } else if duration < Duration::days(1) {
        let hours = duration.num_hours();
        if hours == 1 {
            "1 hour ago".to_string()
        } else {
            format!("{} hours ago", duration.num_hours())
        }
    } else if duration < Duration::days(2) {
        "yesterday".to_string()
    } else if duration < Duration::weeks(1) {
        format!("{} days ago", duration.num_days())
    } else if duration < Duration::weeks(2) {
        "1 week ago".to_string()
    } else if duration < Duration::days(60) {
        format!("{} weeks ago", duration.num_weeks())
    } else {
        format!("{} months ago", duration.num_days() / 30)
    }
}

pub fn create_tag_id(input: &str) -> String {
    let input = input.trim();

    let invalid_characters = Regex::new(r"[^-A-Za-z0-9_)(]").expect("hardcoded regex to compile");
    let input = invalid_characters.replace_all(input, "_").into_owned();

    let consecutive_underscores = Regex::new(r"(__+)").expect("hardcoded regex to compile");
    consecutive_underscores.replace_all(&input, "_").into_owned()
}

pub fn create_sticker_set_id(set_title: &str, bot_username: &str, rng: &impl env::Rng) -> StickerSetId {
    let invalid_characters = Regex::new(r"[^A-Za-z0-9_]").expect("hardcoded regex to compile");
    let set_title = invalid_characters.replace_all(set_title, "_").into_owned();

    let set_title: String = set_title.chars().take(24).collect(); // max set id length: 64 characters in total; but we need to make sure the callback handlers can deal with this name
    let set_title = format!("_{set_title}_");

    let consecutive_underscores = Regex::new(r"(__+)").expect("hardcoded regex to compile");
    let set_title = consecutive_underscores.replace_all(&set_title, "_");

    let number = 100_000 + rng.next_u64() % 900_000;
    StickerSetId::from(format!("pack{set_title}{number}_by_{bot_username}"))
}
