use nom::bytes::complete::tag;

use nom::character::complete::{i64, u8};
use nom::combinator::{eof, fail, map, map_res};

use nom::sequence::{preceded, terminated};

use nom::{IResult, Parser};

use nom::{branch::alt, combinator::opt};
use serde::{Deserialize, Serialize};
use std::fmt::Display;
use telegram::UserId;

use crate::message::PrivacyPolicy;
use crate::util::{sticker_id_literal, tag_literal};
use db::Category;
use db::{ModerationTaskStatus, StickerOrder};
use db::{StickerId, StickerSetId};

fn parse_tag_operation(input: &str) -> IResult<&str, TagOperation> {
    alt((
        map(preceded(tag("t"), parse_tag), TagOperation::Tag),
        map(preceded(tag("u"), parse_tag), TagOperation::Untag),
    ))
    .parse(input)
}

fn parse_tag(input: &str) -> IResult<&str, String> {
    let (input, _) = tag(";")(input)?;
    let (input, tag) = tag_literal(input)?;
    Ok((input, tag.to_string()))
}

#[derive(Debug, PartialEq, Eq, Clone, Serialize, Deserialize)]
pub enum TagOperation {
    Tag(String),
    Untag(String),
}
impl Display for TagOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tag(tag) => write!(f, "t;{tag}"),
            Self::Untag(tag) => write!(f, "u;{tag}"),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum TagListAction {
    Add,
    Remove,
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum FavoriteAction {
    Favorite,
    Unfavorite,
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum CallbackData {
    NoAction,
    RemoveLinkedChannel,
    RemoveLinkedUser,
    LinkSelf,
    CreateTag,
    Help,
    Start,
    Settings,
    Blacklist,
    FeatureOverview,
    ExitDialog,
    PopularTags,
    GeneralStats,
    PersonalStats,
    LatestSets,
    UserStats,
    LatestStickers,
    Info,

    RemoveBlacklistedTag(String),
    RemoveContinuousTag(String),
    RemoveAlias(String),
    UserInfo(UserId),
    SetOrder(StickerOrder),
    SetCategory(Option<Category>),
    Privacy(Option<PrivacyPolicy>),

    OwnerPage {
        sticker_id: StickerId,
    },
    StickerSetPage {
        sticker_id: StickerId,
    },
    DownloadSticker {
        sticker_id: StickerId,
    },
    StickerExplorePage {
        sticker_id: StickerId,
    },
    ToggleExampleSticker {
        sticker_id: StickerId,
    },
    ApplyTags {
        sticker_id: StickerId,
    },

    Sticker {
        sticker_id: StickerId,
        operation: Option<TagOperation>,
    },
    FavoriteSticker {
        sticker_id: StickerId,
        operation: FavoriteAction,
    },
    SetLock {
        sticker_id: StickerId,
        lock: bool,
    },
    ToggleRecommendSticker {
        sticker_id: StickerId,
        positive: bool,
    },

    ChangeSetBannedStatus {
        set_name: StickerSetId,
        banned: bool,
        moderation_task_id: i64,
    },
    TagListAction {
        moderation_task_id: i64,
        action: TagListAction,
    },
    ChangeModerationTaskStatus {
        status: ModerationTaskStatus,
        task_id: i64,
    },
    CreateTagForUser {
        user_id: UserId,
    },
}

impl CallbackData {
    pub fn tag_sticker(sticker_id: StickerId, tag: impl Into<String>) -> Self {
        Self::Sticker {
            sticker_id,
            operation: Some(TagOperation::Tag(tag.into())),
        }
    }
    pub fn untag_sticker(sticker_id: StickerId, tag: impl Into<String>) -> Self {
        Self::Sticker {
            sticker_id,
            operation: Some(TagOperation::Untag(tag.into())),
        }
    }
    pub const fn change_set_status(set_name: StickerSetId, banned: bool, moderation_task_id: i64) -> Self {
        Self::ChangeSetBannedStatus { banned, set_name, moderation_task_id }
    }

    pub const fn user_info(user_id: UserId) -> Self {
        Self::UserInfo(user_id)
    }

    pub const fn replaceable(&self) -> bool {
        match self {
            Self::NoAction
            | Self::Start
            | Self::Help
            | Self::Info
            | Self::Settings
            | Self::Privacy(_)
            | Self::Blacklist
            | Self::PopularTags
            | Self::GeneralStats
            | Self::PersonalStats
            | Self::UserStats
            | Self::LatestSets
            | Self::LatestStickers
            | Self::StickerSetPage { .. }
            | Self::OwnerPage { .. }
            | Self::StickerExplorePage { .. }
            | Self::Sticker { operation: None, .. } => true,
            Self::Sticker { operation: Some(_), .. }
            | Self::RemoveLinkedChannel
            | Self::RemoveLinkedUser
            | Self::LinkSelf
            | Self::CreateTag
            | Self::FeatureOverview
            | Self::ExitDialog
            | Self::RemoveBlacklistedTag(_)
            | Self::RemoveContinuousTag(_)
            | Self::RemoveAlias(_)
            | Self::UserInfo(_)
            | Self::SetOrder(_)
            | Self::SetCategory(_)
            | Self::DownloadSticker { .. }
            | Self::ToggleExampleSticker { .. }
            | Self::ApplyTags { .. }
            | Self::FavoriteSticker { .. }
            | Self::SetLock { .. }
            | Self::ToggleRecommendSticker { .. }
            | Self::ChangeSetBannedStatus { .. }
            | Self::TagListAction { .. }
            | Self::ChangeModerationTaskStatus { .. }
            | Self::CreateTagForUser { .. } => false,
        }
    }
}

fn parse_callback_data(input: &str) -> IResult<&str, CallbackData> {
    terminated(
        alt((
            alt((
                parse_simple,
                parse_remove_blacklist_data,
                parse_remove_continuous_tag,
                parse_sticker_data,
                parse_remove_set_data,
                parse_moderation_task_tatus,
                parse_user_info_data,
                parse_order_data,
                parse_set_category,
                parse_privacy_policy,
                parse_remove_alias,
                parse_lock_data,
            )),
            alt((
                parse_recommend_sticker,
                parse_sticker_set_page,
                parse_owner_page,
                parse_download_sticker,
                parse_sticker_explore_page,
                parse_toggle_example_sticker,
                parse_apply_tags,
                parse_favorite_sticker_data,
                parse_tag_list_action,
                parse_create_tag_for_user,
            )),
        )),
        eof,
    )
    .parse(input)
}

fn parse_simple(input: &str) -> IResult<&str, CallbackData> {
    alt((
        map(tag("start"), |_| CallbackData::Start),
        map(tag("settings"), |_| CallbackData::Settings),
        map(tag("features"), |_| CallbackData::FeatureOverview),
        map(tag("exdia"), |_| CallbackData::ExitDialog),
        map(tag("pop"), |_| CallbackData::PopularTags),
        map(tag("gstats"), |_| CallbackData::GeneralStats),
        map(tag("pstats"), |_| CallbackData::PersonalStats),
        map(tag("ustats"), |_| CallbackData::UserStats),
        map(tag("lsets"), |_| CallbackData::LatestSets),
        map(tag("lstickers"), |_| CallbackData::LatestStickers),
        map(tag("help"), |_| CallbackData::Help),
        map(tag("blacklist"), |_| CallbackData::Blacklist),
        map(tag("info"), |_| CallbackData::Info),
        map(tag("noaction"), |_| CallbackData::NoAction),
        map(tag("removeuser"), |_| CallbackData::RemoveLinkedUser),
        map(tag("linkself"), |_| CallbackData::LinkSelf),
        map(tag("createtag"), |_| CallbackData::CreateTag),
        map(tag("removechannel"), |_| CallbackData::RemoveLinkedChannel),
    ))
    .parse(input)
}

fn parse_create_tag_for_user(input: &str) -> IResult<&str, CallbackData> {
    map((tag("ctfu;"), map_res(i64, UserId::try_from)), |(_, user_id)| CallbackData::CreateTagForUser { user_id })
        .parse(input)
}

fn parse_tag_list_action(input: &str) -> IResult<&str, CallbackData> {
    map(
        (
            tag("tla;"),
            i64,
            tag(";"),
            alt((map(tag("add"), |_| TagListAction::Add), map(tag("remove"), |_| TagListAction::Remove))),
        ),
        |(_, moderation_task_id, _, action)| CallbackData::TagListAction { action, moderation_task_id },
    )
    .parse(input)
}

fn parse_favorite_sticker_data(input: &str) -> IResult<&str, CallbackData> {
    map(
        (
            tag("fav;"),
            sticker_id_literal,
            tag(";"),
            alt((map(tag("add"), |_| FavoriteAction::Favorite), map(tag("remove"), |_| FavoriteAction::Unfavorite))),
        ),
        |(_, sticker_id, _, operation)| CallbackData::FavoriteSticker {
            sticker_id: StickerId::from(sticker_id),
            operation,
        },
    )
    .parse(input)
}

fn parse_owner_page(input: &str) -> IResult<&str, CallbackData> {
    let (input, _) = tag("owner;")(input)?;
    let (input, sticker_id) = sticker_id_literal(input)?;
    Ok((input, CallbackData::OwnerPage { sticker_id: StickerId::from(sticker_id) }))
}

fn parse_sticker_set_page(input: &str) -> IResult<&str, CallbackData> {
    let (input, _) = tag("ssp;")(input)?;
    let (input, sticker_id) = sticker_id_literal(input)?;
    Ok((input, CallbackData::StickerSetPage { sticker_id: StickerId::from(sticker_id) }))
}

fn parse_download_sticker(input: &str) -> IResult<&str, CallbackData> {
    let (input, _) = tag("dls;")(input)?;
    let (input, sticker_id) = sticker_id_literal(input)?;
    Ok((input, CallbackData::DownloadSticker { sticker_id: StickerId::from(sticker_id) }))
}

fn parse_sticker_explore_page(input: &str) -> IResult<&str, CallbackData> {
    let (input, _) = tag("sep;")(input)?;
    let (input, sticker_id) = sticker_id_literal(input)?;
    Ok((input, CallbackData::StickerExplorePage { sticker_id: StickerId::from(sticker_id) }))
}

fn parse_toggle_example_sticker(input: &str) -> IResult<&str, CallbackData> {
    let (input, _) = tag("tex;")(input)?;
    let (input, sticker_id) = sticker_id_literal(input)?;
    Ok((input, CallbackData::ToggleExampleSticker { sticker_id: StickerId::from(sticker_id) }))
}

fn parse_apply_tags(input: &str) -> IResult<&str, CallbackData> {
    let (input, _) = tag("apptags;")(input)?;
    let (input, sticker_id) = sticker_id_literal(input)?;
    Ok((input, CallbackData::ApplyTags { sticker_id: StickerId::from(sticker_id) }))
}

fn parse_recommend_sticker(input: &str) -> IResult<&str, CallbackData> {
    let (input, _) = tag("rec;")(input)?;
    let (input, sticker_id) = sticker_id_literal(input)?;
    let (input, _) = tag(";")(input)?;
    alt((
        map(tag("positive"), |_| CallbackData::ToggleRecommendSticker {
            positive: true,
            sticker_id: StickerId::from(sticker_id),
        }),
        map(tag("negative"), |_| CallbackData::ToggleRecommendSticker {
            positive: false,
            sticker_id: StickerId::from(sticker_id),
        }),
    ))
    .parse(input)
}

fn parse_lock_data(input: &str) -> IResult<&str, CallbackData> {
    let (input, _) = tag("lock;")(input)?;
    let (input, sticker_id) = sticker_id_literal(input)?;
    let (input, _) = tag(";")(input)?;
    alt((
        map(tag("lock"), |_| CallbackData::SetLock {
            lock: true,
            sticker_id: StickerId::from(sticker_id),
        }),
        map(tag("unlock"), |_| CallbackData::SetLock {
            lock: false,
            sticker_id: StickerId::from(sticker_id),
        }),
    ))
    .parse(input)
}

fn parse_order_data(input: &str) -> IResult<&str, CallbackData> {
    let (input, _) = tag("order;")(input)?;
    let order = serde_json::from_str(input);
    order.map_or_else(|_| fail().parse(input), |order| Ok(("", CallbackData::SetOrder(order))))
}

fn parse_set_category(input: &str) -> IResult<&str, CallbackData> {
    alt((
        map(preceded(tag("cat;"), u8), |cat| CallbackData::SetCategory(Category::try_from(i64::from(cat)).ok())),
        map(tag("cat;none"), |_| CallbackData::SetCategory(None)),
    ))
    .parse(input)
}

fn parse_privacy_policy(input: &str) -> IResult<&str, CallbackData> {
    map(preceded(tag("ppolicy;"), u8), |p| CallbackData::Privacy(PrivacyPolicy::try_from(i64::from(p)).ok()))
        .parse(input)
}

fn parse_remove_alias(input: &str) -> IResult<&str, CallbackData> {
    map(preceded(tag("ras;"), tag_literal), |tag| CallbackData::RemoveAlias(tag.to_string())).parse(input)
}

fn parse_user_info_data(input: &str) -> IResult<&str, CallbackData> {
    let (input, _) = tag("userinfo")(input)?;
    let (input, _) = tag(";")(input)?;
    let (input, user_id) = map_res(i64, UserId::try_from).parse(input)?;
    Ok((input, CallbackData::UserInfo(user_id)))
}

fn parse_remove_set_data(input: &str) -> IResult<&str, CallbackData> {
    let (input, _) = tag("b")(input)?;
    let (input, task_id) = i64(input)?;
    let (input, banned) = alt((map(tag("b"), |_| true), map(tag("u"), |_| false))).parse(input)?;
    let (input, set_name) = tag_literal(input)?; // TODO: add separate set_name parser
    Ok((
        input,
        CallbackData::ChangeSetBannedStatus {
            banned,
            set_name: StickerSetId::from(set_name),
            moderation_task_id: task_id,
        },
    ))
}

fn parse_moderation_task_tatus(input: &str) -> IResult<&str, CallbackData> {
    let (input, _) = tag("modtask;")(input)?;
    let (input, task_id) = i64(input)?;
    let (input, _) = tag(";")(input)?;
    let (input, status) = i64(input)?;
    let Some(status) = ModerationTaskStatus::try_from(status).ok() else {
        return fail().parse(input);
    };
    Ok((input, CallbackData::ChangeModerationTaskStatus { status, task_id }))
}

fn parse_remove_blacklist_data(input: &str) -> IResult<&str, CallbackData> {
    map(preceded(tag("removebl;"), tag_literal), |tag| CallbackData::RemoveBlacklistedTag(tag.to_string())).parse(input)
}

fn parse_remove_continuous_tag(input: &str) -> IResult<&str, CallbackData> {
    map(preceded(tag("removec;"), tag_literal), |tag| CallbackData::RemoveContinuousTag(tag.to_string())).parse(input)
}

fn parse_sticker_data(input: &str) -> IResult<&str, CallbackData> {
    let (input, _) = tag("s")(input)?;
    let (input, _) = tag(";")(input)?;
    let (input, sticker_id) = sticker_id_literal(input)?;
    let (input, _) = tag(";")(input)?;
    let (input, operation) = opt(parse_tag_operation).parse(input)?;
    Ok((
        input,
        CallbackData::Sticker {
            sticker_id: StickerId::from(sticker_id),
            operation,
        },
    ))
}

impl TryFrom<String> for CallbackData {
    type Error = anyhow::Error;

    fn try_from(input: String) -> Result<Self, Self::Error> {
        let (_, data) = parse_callback_data(&input).map_err(|err| anyhow::anyhow!("invalid callback data: {}", err))?;
        Ok(data)
    }
}

impl Display for CallbackData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sticker { sticker_id, operation } => {
                let operation = operation.as_ref().map_or_else(String::new, |op| op.to_string());
                write!(f, "s;{sticker_id};{operation}")
            }
            Self::Help => write!(f, "help"),
            Self::FeatureOverview => write!(f, "features"),
            Self::ExitDialog => write!(f, "exdia"),
            Self::PopularTags => write!(f, "pop"),
            Self::GeneralStats => write!(f, "gstats"),
            Self::PersonalStats => write!(f, "pstats"),
            Self::UserStats => write!(f, "ustats"),
            Self::LatestSets => write!(f, "lsets"),
            Self::LatestStickers => write!(f, "lstickers"),
            Self::FavoriteSticker { operation, sticker_id } => {
                let operation = match operation {
                    FavoriteAction::Favorite => "add",
                    FavoriteAction::Unfavorite => "remove",
                };
                write!(f, "fav;{sticker_id};{operation}")
            }
            Self::TagListAction { action, moderation_task_id } => {
                let action = match *action {
                    TagListAction::Add => "add",
                    TagListAction::Remove => "remove",
                };
                write!(f, "tla;{moderation_task_id};{action}")
            }
            Self::CreateTagForUser { user_id } => write!(f, "ctfu;{user_id}"),
            Self::Settings => write!(f, "settings"),
            Self::Start => write!(f, "start"),
            Self::Blacklist => write!(f, "blacklist"),
            Self::NoAction => write!(f, "noaction"),
            Self::RemoveLinkedUser => write!(f, "removeuser"),
            Self::LinkSelf => write!(f, "linkself"),
            Self::CreateTag => write!(f, "createtag"),
            Self::RemoveLinkedChannel => write!(f, "removechannel"),
            Self::StickerSetPage { sticker_id } => write!(f, "ssp;{sticker_id}"),
            Self::OwnerPage { sticker_id } => write!(f, "owner;{sticker_id}"),
            Self::DownloadSticker { sticker_id } => write!(f, "dls;{sticker_id}"),
            Self::StickerExplorePage { sticker_id } => write!(f, "sep;{sticker_id}"),
            Self::ToggleExampleSticker { sticker_id } => write!(f, "tex;{sticker_id}"),
            Self::ApplyTags { sticker_id } => write!(f, "apptags;{sticker_id}"),
            Self::RemoveBlacklistedTag(tag) => write!(f, "removebl;{tag}"),
            Self::RemoveContinuousTag(tag) => write!(f, "removec;{tag}"),
            Self::RemoveAlias(tag) => write!(f, "ras;{tag}"),
            Self::ChangeSetBannedStatus { set_name, banned, moderation_task_id } => {
                let action = if *banned { "b" } else { "u" };
                write!(f, "b{moderation_task_id}{action}{set_name}")
            }
            Self::ChangeModerationTaskStatus { status, task_id } => {
                write!(f, "modtask;{task_id};{}", i64::from(*status))
            }
            Self::Info => write!(f, "info"),
            Self::UserInfo(user_id) => write!(f, "userinfo;{user_id}"),
            Self::SetOrder(order) => {
                let order = serde_json::to_string(order).unwrap_or_default();
                write!(f, "order;{order}")
            }
            Self::SetCategory(category) => {
                let category = category
                    .as_ref()
                    .map_or_else(|| "none".to_string(), |category| i64::from(*category).to_string());
                write!(f, "cat;{category}")
            }
            Self::Privacy(pp) => {
                let pp = pp
                    .as_ref()
                    .map_or_else(|| "0".to_string(), |pp| i64::from(*pp).to_string());
                write!(f, "ppolicy;{pp}")
            }
            Self::SetLock { lock, sticker_id } => {
                let lock = if *lock { "lock" } else { "unlock" };
                write!(f, "lock;{sticker_id};{lock}")
            }
            Self::ToggleRecommendSticker { positive, sticker_id } => {
                let positive = if *positive { "positive" } else { "negative" };
                write!(f, "rec;{sticker_id};{positive}")
            }
        }
    }
}

impl From<CallbackData> for String {
    fn from(value: CallbackData) -> Self {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn parse_fail() {
        let result = CallbackData::try_from(String::new());
        assert!(result.expect_err("empty data").to_string().contains("Parsing Error"));
    }

    #[test]
    fn parse_sticker_tag() -> Result<()> {
        let data = CallbackData::try_from("s;5uh33fj84abc;t;male".to_string())?;
        assert_eq!(
            CallbackData::Sticker {
                sticker_id: StickerId::from("5uh33fj84abc"),
                operation: Some(TagOperation::Tag("male".to_string())),
            },
            data
        );
        Ok(())
    }

    #[test]
    fn parse_sticker_untag() -> Result<()> {
        let data = CallbackData::try_from("s;5uh33fj84abc;u;male".to_string())?;
        assert_eq!(
            CallbackData::Sticker {
                sticker_id: StickerId::from("5uh33fj84abc"),
                operation: Some(TagOperation::Untag("male".to_string())),
            },
            data
        );
        Ok(())
    }

    #[test]
    fn parse_stringify_help() -> Result<()> {
        let data = CallbackData::try_from("help".to_string())?;
        assert_eq!(data, CallbackData::Help);
        assert_eq!(data.to_string(), "help");
        Ok(())
    }

    #[test]
    fn parse_stringify_start() -> Result<()> {
        let data = CallbackData::try_from("start".to_string())?;
        assert_eq!(data, CallbackData::Start);
        assert_eq!(data.to_string(), "start");
        Ok(())
    }
}
