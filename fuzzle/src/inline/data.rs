use crate::bot::UserError;
use crate::util::{parse_emoji, set_name_literal, sticker_id_literal, tag_literal};
use db::Emoji;
use db::StickerId;
use db::StickerSetId;
use itertools::Itertools;
use nom::Finish;
use nom::IResult;
use nom::Parser;
use nom::branch::alt;
use nom::bytes::complete::tag;
use nom::bytes::complete::take_while;
use nom::character::complete::digit1;
use nom::character::complete::multispace0;
use nom::character::complete::multispace1;
use nom::combinator::eof;
use nom::combinator::map;
use nom::combinator::map_res;
use nom::multi::separated_list0;
use nom::sequence::delimited;
use nom::sequence::{preceded, terminated};
use std::fmt::Display;
use std::str::FromStr;
use telegram::UserId;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum SetOperation {
    Tag,
    Untag,
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum InlineQueryData {
    SearchTagsForSticker {
        tags: Vec<Vec<String>>,
        unique_id: StickerId,
    },
    SearchTagsForStickerSet {
        tags: Vec<Vec<String>>,
        set_name: StickerSetId,
        operation: SetOperation,
    },
    SearchTagsForContinuousTagMode {
        tags: Vec<Vec<String>>,
        operation: SetOperation,
    },
    SearchTagsForBlacklist {
        tags: Vec<String>,
    },
    SearchStickers {
        tags: Vec<String>,
        emoji: Vec<Emoji>,
        text: Option<String>,
    },
    ListAllTagsFromSet {
        sticker_id: StickerId,
    },
    AddToUserSet {
        sticker_id: StickerId,
        set_title: Option<String>,
    },
    ListAllSetsThatContainSticker {
        sticker_id: StickerId,
    },
    ListOverlappingSets {
        sticker_id: StickerId,
    },
    ListSetStickersByDate {
        sticker_id: StickerId,
    },
    SearchSimilarStickers {
        unique_id: StickerId,
        tags: Vec<String>,
        emoji: Vec<Emoji>,
    },
    SearchLikePicture {
        picture_id: String,
        tags: Vec<String>,
        emoji: Vec<Emoji>,
    },
    ListMostDuplicatedStickers,
    ListMostUsedEmojis,
    ListAllSets {
        text: String,
    },
    TopOwners,
    ListRecommendationModeRecommendations,
    SetsByUserId {
        user_id: UserId,
    },
    TagCreatorTagId {
        tag_id: String,
        kind: TagKind,
    },
    ReportSet {
        set_id: StickerSetId,
    },
}

db::int_enum! {
    #[derive(Default, Debug, PartialEq, Eq, Clone, Copy)]
    pub enum TagKind {
        #[default]
        Main = 0,
        Alias = 1,
    }
}

impl FromStr for TagKind {
    type Err = UserError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s: u8 = s.parse().ok().ok_or_else(|| UserError::ParseError(0, s.to_string()))?;
        Ok(Self::try_from(i64::from(s)).unwrap_or_default())
    }
}

impl InlineQueryData {
    #[must_use]
    pub const fn empty_sticker_query(unique_id: StickerId) -> Self {
        Self::SearchTagsForSticker { unique_id, tags: vec![] }
    }

    #[must_use]
    pub const fn sticker_query(unique_id: StickerId, tags: Vec<Vec<String>>) -> Self {
        Self::SearchTagsForSticker { unique_id, tags }
    }

    #[must_use]
    pub const fn similar(unique_id: StickerId) -> Self {
        Self::SearchSimilarStickers { unique_id, tags: vec![], emoji: vec![] }
    }

    #[must_use]
    pub const fn picture(picture_id: String) -> Self {
        Self::SearchLikePicture { picture_id, tags: vec![], emoji: vec![] }
    }

    #[must_use]
    pub const fn blacklist_query(tags: Vec<String>) -> Self {
        Self::SearchTagsForBlacklist { tags }
    }

    #[must_use]
    pub const fn set_operation(set_name: StickerSetId, tags: Vec<Vec<String>>, operation: SetOperation) -> Self {
        Self::SearchTagsForStickerSet { set_name, operation, tags }
    }

    #[must_use]
    pub const fn continuous_tag_mode(tags: Vec<Vec<String>>, operation: SetOperation) -> Self {
        Self::SearchTagsForContinuousTagMode { operation, tags }
    }

    #[must_use]
    pub const fn tag_creator(tag_id: String, kind: TagKind) -> Self {
        Self::TagCreatorTagId { tag_id, kind }
    }

    #[must_use]
    pub const fn search_emoji(tags: Vec<String>, emoji: Vec<Emoji>) -> Self {
        Self::SearchStickers { emoji, tags, text: None }
    }

    #[must_use]
    pub const fn search(tags: Vec<String>) -> Self {
        Self::SearchStickers { emoji: vec![], tags, text: None }
    }

    #[must_use]
    pub const fn search_text(tags: Vec<String>, emoji: Vec<Emoji>, text: String) -> Self {
        Self::SearchStickers { emoji, tags, text: Some(text) }
    }

    #[must_use]
    pub const fn sets(sticker_id: StickerId) -> Self {
        Self::ListAllSetsThatContainSticker { sticker_id }
    }

    #[must_use]
    pub const fn overlapping_sets(sticker_id: StickerId) -> Self {
        Self::ListOverlappingSets { sticker_id }
    }

    #[must_use]
    pub const fn set_stickers_by_date(sticker_id: StickerId) -> Self {
        Self::ListSetStickersByDate { sticker_id }
    }

    #[must_use]
    pub const fn all_set_tags(sticker_id: StickerId) -> Self {
        Self::ListAllTagsFromSet { sticker_id }
    }

    #[must_use]
    pub const fn most_duplicated_stickers() -> Self {
        Self::ListMostDuplicatedStickers
    }

    #[must_use]
    pub const fn most_used_emojis() -> Self {
        Self::ListMostUsedEmojis
    }

    #[must_use]
    pub const fn recommendations() -> Self {
        Self::ListRecommendationModeRecommendations
    }

    #[must_use]
    pub const fn add_to_user_set(sticker_id: StickerId) -> Self {
        Self::AddToUserSet { sticker_id, set_title: None }
    }
}

fn parse_tags(input: &str) -> IResult<&str, Vec<String>> {
    map(delimited(multispace0, separated_list0(multispace1, tag_literal), multispace0), |tags| {
        tags.into_iter().map(|s| s.to_string()).collect_vec()
    })
    .parse(input)
}

pub fn parse_comma_separated_tags(input: &str) -> IResult<&str, Vec<Vec<String>>> {
    map(delimited(multispace0, separated_list0(tag(","), parse_tags), multispace0), |tags| {
        tags.into_iter().filter(|t| !t.is_empty()).collect_vec()
    })
    .parse(input)
}

enum EmojiOrTag {
    Emoji(Emoji),
    Tag(String),
}

fn parse_tags_and_emojis(input: &str) -> IResult<&str, (Vec<String>, Vec<Emoji>)> {
    map(
        delimited(
            multispace0,
            separated_list0(
                multispace1,
                alt((map(tag_literal, |tag| EmojiOrTag::Tag(tag.to_string())), map(parse_emoji, EmojiOrTag::Emoji))),
            ),
            multispace0,
        ),
        |entries| {
            let mut tags = Vec::new();
            let mut emojis = Vec::new();
            for entry in entries {
                match entry {
                    EmojiOrTag::Emoji(e) => emojis.push(e),
                    EmojiOrTag::Tag(t) => tags.push(t),
                }
            }
            (tags, emojis)
        },
    )
    .parse(input)
}

fn parse_search_with_text(input: &str) -> IResult<&str, InlineQueryData> {
    let mut start = 0;
    for piece in input.split_inclusive(char::is_whitespace) {
        let word = piece.trim_end();
        if word.eq_ignore_ascii_case("similar") {
            let (before, rest) = input.split_at_checked(start).unwrap_or_default();
            let text = rest.get(word.len()..).unwrap_or_default().trim();
            let (_, (tags, emoji)) = terminated(parse_tags_and_emojis, eof).parse(before)?;
            let text = (!text.is_empty()).then(|| text.to_string());
            return Ok(("", InlineQueryData::SearchStickers { tags, emoji, text }));
        }
        start += piece.len();
    }
    Err(nom::Err::Error(nom::error::Error::new(input, nom::error::ErrorKind::Tag)))
}

fn parse_inline_query_data(input: &str) -> IResult<&str, InlineQueryData> {
    terminated(
        alt((
            alt((
                map(
                    (terminated(preceded(tag("(s:"), sticker_id_literal), tag(")")), parse_comma_separated_tags),
                    |(unique_id, tags)| InlineQueryData::SearchTagsForSticker {
                        unique_id: StickerId::from(unique_id),
                        tags,
                    },
                ),
                map(
                    (
                        alt((map(tag("(se:"), |_| SetOperation::Tag), map(tag("(su:"), |_| SetOperation::Untag))),
                        set_name_literal,
                        tag(")"),
                        parse_comma_separated_tags,
                    ),
                    |(operation, set_name, _, tags)| InlineQueryData::SearchTagsForStickerSet {
                        set_name: StickerSetId::from(set_name),
                        operation,
                        tags,
                    },
                ),
                map(terminated(preceded(tag("(contains:"), sticker_id_literal), tag(")")), |sticker_id| {
                    InlineQueryData::ListAllSetsThatContainSticker { sticker_id: StickerId::from(sticker_id) }
                }),
                map(terminated(preceded(tag("(overlap:"), sticker_id_literal), tag(")")), |sticker_id| {
                    InlineQueryData::ListOverlappingSets { sticker_id: StickerId::from(sticker_id) }
                }),
                map(terminated(preceded(tag("(dates:"), sticker_id_literal), tag(")")), |sticker_id| {
                    InlineQueryData::ListSetStickersByDate { sticker_id: StickerId::from(sticker_id) }
                }),
                map(
                    terminated(
                        preceded(tag("(usersets:"), map_res(map_res(digit1, str::parse::<i64>), UserId::try_from)),
                        tag(")"),
                    ),
                    |user_id| InlineQueryData::SetsByUserId { user_id },
                ),
                map(terminated(preceded(tag("(settags:"), sticker_id_literal), tag(")")), |sticker_id| {
                    InlineQueryData::ListAllTagsFromSet { sticker_id: StickerId::from(sticker_id) }
                }),
                map(
                    (tag("(add:"), sticker_id_literal, tag(")"), take_while(|_| true)),
                    |(_, sticker_id, _, set_title)| InlineQueryData::AddToUserSet {
                        sticker_id: StickerId::from(sticker_id),
                        set_title: {
                            let title = set_title.trim();
                            if title.is_empty() {
                                None
                            } else {
                                Some(title.to_string())
                            }
                        },
                    },
                ),
            )),
            alt((
                map(preceded(tag("(blacklist)"), parse_tags), |tags| InlineQueryData::SearchTagsForBlacklist { tags }),
                map(preceded(tag("(tag)"), take_while(|_| true)), |tag_id: &str| InlineQueryData::TagCreatorTagId {
                    tag_id: tag_id.to_string(),
                    kind: TagKind::Main,
                }),
                map(preceded(tag("(alias)"), take_while(|_| true)), |tag_id: &str| InlineQueryData::TagCreatorTagId {
                    tag_id: tag_id.to_string(),
                    kind: TagKind::Alias,
                }),
                map(tag("(dup)"), |_| InlineQueryData::ListMostDuplicatedStickers),
                map(tag("(emo)"), |_| InlineQueryData::ListMostUsedEmojis),
                map(preceded(tag("(sets)"), take_while(|_| true)), |text: &str| InlineQueryData::ListAllSets {
                    text: text.trim().to_string(),
                }),
                map(tag("(owners)"), |_| InlineQueryData::TopOwners),
                map(tag("(rec)"), |_| InlineQueryData::ListRecommendationModeRecommendations),
                map(
                    (
                        alt((map(tag("(cont)"), |_| SetOperation::Tag), map(tag("(-cont)"), |_| SetOperation::Untag))),
                        parse_comma_separated_tags,
                    ),
                    |(operation, tags)| InlineQueryData::SearchTagsForContinuousTagMode { operation, tags },
                ),
                map(
                    (terminated(preceded(tag("(similar:"), sticker_id_literal), tag(")")), parse_tags_and_emojis),
                    |(unique_id, (tags, emoji))| InlineQueryData::SearchSimilarStickers {
                        unique_id: StickerId::from(unique_id),
                        tags,
                        emoji,
                    },
                ),
                map(
                    (terminated(preceded(tag("(picture:"), sticker_id_literal), tag(")")), parse_tags_and_emojis),
                    |(picture_id, (tags, emoji))| InlineQueryData::SearchLikePicture {
                        picture_id: picture_id.to_string(),
                        tags,
                        emoji,
                    },
                ),
                map(terminated(preceded(tag("(reportset:"), set_name_literal), tag(")")), |set_id| {
                    InlineQueryData::ReportSet { set_id: StickerSetId::from(set_id) }
                }),
                parse_search_with_text,
                map(parse_tags_and_emojis, |(tags, emoji)| InlineQueryData::SearchStickers { emoji, tags, text: None }),
            )),
        )),
        (multispace0, eof),
    )
    .parse(input)
}

impl TryFrom<String> for InlineQueryData {
    type Error = UserError;

    fn try_from(input: String) -> Result<Self, Self::Error> {
        let (_, data) = Finish::finish(parse_inline_query_data(&input))
            .map_err(|err| UserError::ParseError(input.len() - err.input.len(), err.input.to_string()))?;
        Ok(data)
    }
}

impl Display for InlineQueryData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self {
            Self::SearchTagsForSticker { unique_id, tags } => {
                let tags = tags.iter().map(|t| t.join(" ")).join(", ");
                write!(f, "(s:{unique_id}) {tags}")
            }
            Self::ListAllSetsThatContainSticker { sticker_id } => {
                write!(f, "(contains:{sticker_id}) ")
            }
            Self::ListOverlappingSets { sticker_id } => {
                write!(f, "(overlap:{sticker_id}) ")
            }
            Self::ListSetStickersByDate { sticker_id } => {
                write!(f, "(dates:{sticker_id}) ")
            }
            Self::ListAllTagsFromSet { sticker_id } => {
                write!(f, "(settags:{sticker_id}) ")
            }
            Self::AddToUserSet { sticker_id, set_title } => {
                write!(f, "(add:{sticker_id}) {}", set_title.as_deref().unwrap_or_default())
            }
            Self::SearchStickers { emoji, tags, text } => {
                let tags = tags.join(" ");
                let emoji = emoji.iter().map(|e| e.to_string_with_variant()).join(" ");
                write!(f, "{emoji}")?;
                if !emoji.is_empty() {
                    write!(f, " ")?;
                }
                write!(f, "{tags}")?;
                match text {
                    Some(text) if tags.is_empty() && emoji.is_empty() => write!(f, "similar {text}"),
                    Some(text) => write!(f, " similar {text}"),
                    None => Ok(()),
                }
            }
            Self::SearchTagsForBlacklist { tags } => {
                let tags = tags.join(" ");
                write!(f, "(blacklist) {tags}")
            }
            Self::SearchTagsForStickerSet {
                set_name,
                operation: SetOperation::Tag,
                tags,
            } => {
                let tags = tags.iter().map(|t| t.join(" ")).join(", ");
                write!(f, "(se:{set_name}) {tags}")
            }
            Self::SearchTagsForStickerSet {
                set_name,
                operation: SetOperation::Untag,
                tags,
            } => {
                let tags = tags.iter().map(|t| t.join(" ")).join(", ");
                write!(f, "(su:{set_name}) {tags}")
            }
            Self::TagCreatorTagId { tag_id, kind: TagKind::Main } => write!(f, "(tag) {tag_id}"),
            Self::TagCreatorTagId { tag_id, kind: TagKind::Alias } => write!(f, "(alias) {tag_id}"),
            Self::SearchTagsForContinuousTagMode { operation: SetOperation::Tag, tags } => {
                let tags = tags.iter().map(|t| t.join(" ")).join(", ");
                write!(f, "(cont) {tags}")
            }
            Self::SearchTagsForContinuousTagMode { operation: SetOperation::Untag, tags } => {
                let tags = tags.iter().map(|t| t.join(" ")).join(", ");
                write!(f, "(-cont) {tags}")
            }
            Self::SearchSimilarStickers { unique_id, tags, emoji } => {
                let search = Self::SearchStickers {
                    tags: tags.clone(),
                    emoji: emoji.clone(),
                    text: None,
                };
                write!(f, "(similar:{unique_id}) {search}")
            }
            Self::SearchLikePicture { picture_id, tags, emoji } => {
                let search = Self::SearchStickers {
                    tags: tags.clone(),
                    emoji: emoji.clone(),
                    text: None,
                };
                write!(f, "(picture:{picture_id}) {search}")
            }
            Self::ListMostDuplicatedStickers => write!(f, "(dup) "),
            Self::ListMostUsedEmojis => write!(f, "(emo) "),
            Self::ListAllSets { text } => write!(f, "(sets) {text}"),
            Self::TopOwners => write!(f, "(owners) "),
            Self::ListRecommendationModeRecommendations => write!(f, "(rec) "),
            Self::SetsByUserId { user_id } => write!(f, "(usersets:{user_id}) "),
            Self::ReportSet { set_id } => write!(f, "(reportset:{set_id}) "),
        }
    }
}

impl From<InlineQueryData> for String {
    fn from(value: InlineQueryData) -> Self {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn set_tag_operation() -> Result<()> {
        assert_eq!(
            InlineQueryData::try_from("(se:asdf) dragon uwu".to_string())?,
            InlineQueryData::SearchTagsForStickerSet {
                set_name: StickerSetId::from("asdf"),
                operation: SetOperation::Tag,
                tags: vec![vec!["dragon".to_string(), "uwu".to_string()]],
            }
        );
        Ok(())
    }

    #[test]
    fn stringify_query() {
        let query = InlineQueryData::empty_sticker_query(StickerId::from("asdf"));
        assert_eq!(query.to_string(), "(s:asdf) ");
    }

    #[test]
    fn stringify_tag_query() {
        let query = InlineQueryData::sticker_query(
            StickerId::from("asdf"),
            vec![vec!["male".to_string(), "female".to_string()]],
        );
        assert_eq!(query.to_string(), "(s:asdf) male female");
    }

    #[test]
    fn stringify_tag_query_multiple() {
        let query = InlineQueryData::sticker_query(
            StickerId::from("asdf"),
            vec![vec!["male".to_string(), "female".to_string()], vec!["asdf".to_string()]],
        );
        assert_eq!(query.to_string(), "(s:asdf) male female, asdf");
    }

    #[test]
    fn parse_query() -> Result<(), UserError> {
        let query = InlineQueryData::try_from("male female".to_string())?;
        assert_eq!(query, InlineQueryData::search(vec!["male".to_string(), "female".to_string()]));
        Ok(())
    }

    #[test]
    fn parse_emoji_query() -> Result<(), UserError> {
        let query = InlineQueryData::try_from("🏳️‍🌈".to_string())?;
        let flag = Emoji::new_from_string_single("🏳️‍🌈");
        assert_eq!(query, InlineQueryData::search_emoji(vec![], vec![flag]));
        Ok(())
    }

    #[test]
    fn parse_blacklist_query() -> Result<(), UserError> {
        let query = InlineQueryData::try_from("(blacklist) attribution".to_string())?;
        assert_eq!(query, InlineQueryData::blacklist_query(vec!["attribution".to_string()]));
        Ok(())
    }
    #[test]
    fn parse_similar_query() -> Result<(), UserError> {
        let query = InlineQueryData::try_from("(similar:AgADnBkAAh2r) 🦊 fox -feline".to_string())?;
        let want = InlineQueryData::SearchSimilarStickers {
            unique_id: StickerId::from("AgADnBkAAh2r"),
            tags: vec!["fox".to_string(), "-feline".to_string()],
            emoji: vec![Emoji::new_from_string_single("🦊")],
        };
        assert_eq!(query, want);
        assert_eq!(InlineQueryData::try_from(want.to_string())?, want);
        assert_eq!(InlineQueryData::similar(StickerId::from("AgADnBkAAh2r")).to_string(), "(similar:AgADnBkAAh2r) ");
        Ok(())
    }

    #[test]
    fn parse_picture_query() -> Result<(), UserError> {
        let query = InlineQueryData::try_from("(picture:AQADx-8_Ab) 🦊 fox".to_string())?;
        let want = InlineQueryData::SearchLikePicture {
            picture_id: "AQADx-8_Ab".to_string(),
            tags: vec!["fox".to_string()],
            emoji: vec![Emoji::new_from_string_single("🦊")],
        };
        assert_eq!(query, want);
        assert_eq!(InlineQueryData::try_from(want.to_string())?, want);
        Ok(())
    }

    #[test]
    fn parse_text_query() -> Result<(), UserError> {
        let query = InlineQueryData::try_from("🐱 cat -human Similar sitting inside a box ".to_string())?;
        let want = InlineQueryData::search_text(
            vec!["cat".to_string(), "-human".to_string()],
            vec![Emoji::new_from_string_single("🐱")],
            "sitting inside a box".to_string(),
        );
        assert_eq!(query, want);
        assert_eq!(InlineQueryData::try_from(want.to_string())?, want);
        let query = InlineQueryData::try_from("cat similar".to_string())?;
        assert_eq!(query, InlineQueryData::search(vec!["cat".to_string()]));
        Ok(())
    }
}
