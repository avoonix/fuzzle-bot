#![expect(clippy::future_not_send)]

use crate::background_tasks::TagManagerService;
use crate::bot::BotError;
use crate::util::{format_relative_time, group_by_time};
use crate::web::shared::AppState;
use actix_web::web::Data;
use actix_web::web::Form;
use actix_web::web::Path;
use actix_web::{HttpRequest, Responder, get, post};
use chrono::DateTime;
use db::{Emoji, StickerId, StickerSetId, parse_first_emoji};
use db::{Order, Priority, Sticker, StickerSet};
use itertools::Itertools;
use maud::{DOCTYPE, Markup, PreEscaped, html};
use search::Like;
use serde::Deserialize;

const PAGE_SIZE: i64 = 300;

#[get("/")]
pub async fn index(req: HttpRequest, data: Data<AppState>) -> Result<Markup, BotError> {
    let host = format!("{}", req.uri());
    let title = &data.config.bot_display_name;
    let desc = "Hi there";
    let lang = "en";
    let stats = data.database.get_stats().await?;
    let tags = data.database.get_popular_tags(20, 0).await?;
    let emojis = data.database.get_most_used_emojis(20, 0).await?;

    let content = html! {
        div class="main-page" {
            h1 {
                (data.config.bot_display_name)
            }
            p {
                "Furry Telegram Sticker Collector"
            }
            p {
                "I organize " (stats.sets) " furry sticker sets • " (stats.taggings) " taggings • " (stats.stickers) " stickers"
            }
            input type="search"
                name="name" placeholder="Search Tags ..."
                hx-post="/search-tags"
                hx-trigger="input changed delay:300ms, search"
                hx-target="#content"
                hx-indicator=".htmx-indicator";

            #content {

            }

            p {
                span class="htmx-indicator" {
                    "Searching ..."
                }
            }


            "Most Used Tags:"
                div class="tag-container" {
                    @for tag in &tags {
                        (tag_list_item(&data.tag_manager, &tag.name, Some(format!("{}", tag.count))))
                    }
                }


            "Most Used Emojis:"
                div class="tag-container" {
                    @for emoji in &emojis {
                        (emoji_list_item(&emoji.0, Some(format!("{}", emoji.1))))
                    }
        }

            (link_btn("/tags".to_string(), "All Tags".to_string()))
            (link_btn("/emojis".to_string(), "All Emojis".to_string()))

        }
    };
    Ok(page(&host, title, desc, lang, content))
}

pub fn tag_list_item(tag_manager: &TagManagerService, tag: &str, counter: Option<String>) -> Markup {
    html! {
        a class="tag" style={"--foreground: "(tag_manager.get_category(tag).unwrap_or_default().to_color_name())";"} href={ "/tag/" (tag) } {
            (tag)
                @match counter {
                    Some(counter) =>
                            div class="tag-counter" {
                                (counter)
                    },
                    None => ""
                }
        }
    }
}

pub fn link_btn(href: String, text: String) -> Markup {
    html! {
                        a class="emoji" href={ (href) } {
                            (text)
                        }
    }
}

pub fn emoji_list_item(emoji: &Emoji, counter: Option<String>) -> Markup {
    html! {
                        a class="emoji" href={ "/emoji/" (emoji.to_string_without_variant()) } {
                            (emoji.to_string_with_variant())

                @match counter {
                    Some(counter) =>
                            div class="emoji-counter" {
                                (counter)
                    },
                    None => ""
                }
                        }
    }
}

#[post("/search-tags")]
pub async fn search_tags(user_input: Form<SearchTagsForm>, data: Data<AppState>) -> Result<Markup, BotError> {
    let suggested_tags = data
        .tag_manager
        .find_tags(&user_input.name.split(" ").map(|s| s.to_string()).collect_vec())
        .await?
        .into_iter()
        .take(20)
        .collect_vec();

    Ok(html! {
        #content {

                div class="tag-container" {
                    @for tag in &suggested_tags {
                        (tag_list_item(&data.tag_manager, tag, None))
                    }
                }
        }
    })
}

pub fn sticker_list_item(sticker_id: &StickerId) -> Markup {
    html! {
                    div {
                        a href={ "/sticker/" (sticker_id) } {
                            img loading="lazy" class="sticker-thumbnail" src={ "/files/stickers/" (sticker_id) "/thumbnail.png" };
                        }
                     }
    }
}

pub fn sticker_set_list_item(set_id: &StickerSetId) -> Markup {
    html! {
                        a class="set-grid-item" href={ "/set/" (set_id) } {
                            div class="set-thumbnail" {
                                img loading="lazy" src={ "/thumbnails/sticker-set/" (set_id) "/image.png" };
                            }
                            div class="set-name" {
                                h4 {
                                    (set_id)
                                }
                                small {
                                    "Sticker Set"
                                }
                            }
                        }
    }
}

#[get("/set/{setId}")]
async fn sticker_set(
    set_id: Path<StickerSetId>,
    data: Data<AppState>,
    req: HttpRequest,
) -> Result<impl Responder, BotError> {
    let set_id = set_id.into_inner();
    let set = data
        .database
        .get_sticker_set_by_id(&set_id)
        .await?
        .ok_or_else(|| crate::bot::not_found(format!("sticker set {set_id}")))?;
    set.last_fetched
        .ok_or_else(|| crate::bot::not_found(format!("fetched sticker set {set_id}")))?;
    let stickers = data
        .without_blacklisted(data.database.get_all_stickers_in_set(&set_id).await?)
        .await?;
    let overlapping_sets = data
        .database
        .get_overlapping_sets(&set_id)
        .await?
        .into_iter()
        .take(20)
        .collect_vec();
    let owner_sets = match set.created_by_user_id {
        Some(owner) => data.database.get_owned_sticker_sets(owner, 20, 0).await?,
        None => vec![],
    };
    let tags = data.database.get_all_sticker_set_tag_counts(&set_id).await?;

    let host = format!("{}", req.uri());
    let title = &data.config.bot_display_name;
    let desc = "Hi there";
    let lang = "en";
    let set_title = set.title_or_id();

    let content = html! {
        #content {
            h1 {
                (set_title)
            }

            "Tags:"
                div class="tag-container" {
                    @for tag in &tags {
                        (tag_list_item(&data.tag_manager, &tag.0, Some(format!("{}", tag.1))))
                    }
                }

                div {

                            a href={ "/set/" (set.id) "/timeline" } {
                                "show sticker set timeline"
                            }

                }

                div {

                            a href={ "https://t.me/addstickers/" (set.id) } {
                                "https://t.me/addstickers/" (set.id)
                            }

                }

            div class="grid" {
                @for sticker in &stickers {
                    (sticker_list_item(&sticker.id))
                }
            }
                h2 {
            "Set Overlaps"
                }

            div class="set-grid" {
                @for set in &overlapping_sets {
                    "Overlap: " (set.1)
                    (sticker_set_list_item(&set.0))
                }
            }

                h2 {
            "Same Owner"
                }
            div class="set-grid" {
                @for set in &owner_sets {
                    (sticker_set_list_item(&set.id))
                }
            }

        }
    };

    Ok(page(&host, title, desc, lang, content))
}

#[get("/sticker/{stickerId}")]
async fn sticker_page(
    sticker_id: Path<StickerId>,
    data: Data<AppState>,
    req: HttpRequest,
) -> Result<impl Responder, BotError> {
    let sticker_id = sticker_id.into_inner();
    let set = data
        .database
        .get_sticker_set_by_sticker_id(&sticker_id)
        .await?
        .ok_or_else(|| crate::bot::not_found(format!("set of sticker {sticker_id}")))?;
    let sticker = data
        .database
        .get_sticker_by_id(&sticker_id)
        .await?
        .ok_or_else(|| crate::bot::not_found(format!("sticker {sticker_id}")))?;
    let other_sets = data
        .database
        .get_sets_containing_file(&sticker.sticker_file_id)
        .await?
        .into_iter()
        .take(20)
        .collect_vec();
    let file = data
        .database
        .get_sticker_file_by_sticker_id(&sticker_id)
        .await?
        .ok_or_else(|| crate::bot::not_found(format!("file of sticker {sticker_id}")))?;
    if !data.blacklisted_files(vec![file.id.clone()]).await?.is_empty() {
        return Err(crate::bot::not_found(format!("sticker {sticker_id}")).into());
    }
    let set_stickers = data
        .without_blacklisted(data.database.get_all_stickers_in_set(&set.id).await?)
        .await?;
    let tags = data.database.get_sticker_tags_by_file_id(&file.id).await?;
    let sticker_type = match file.sticker_type {
        db::StickerType::Animated => "yes (vector/tgs)",
        db::StickerType::Video => "yes (video)",
        db::StickerType::Static => "not animated",
    };

    let file = sticker.sticker_file_id.clone();
    let found = data
        .services
        .import
        .wait_for_vectors(std::slice::from_ref(&file), Priority::Discovery, None)
        .await?;
    let similar_embedding = if found.is_empty() {
        None
    } else {
        let like = Like::Stickers {
            positive: vec![file.to_string()],
            negative: vec![],
        };
        let blacklist = data.config.default_blacklist.clone();
        data.services
            .edge
            .find_like(like, vec![], blacklist, vec![], 20, 0)
            .await?
    };
    let emoji = sticker.emoji.clone();

    let host = format!("{}", req.uri());
    let title = &data.config.bot_display_name;
    let desc = "Hi there";
    let lang = "en";
    let set_title = set.title_or_id();

    let content = html! {
        #content {
            div class="full-width" {

            div class="sticker-container" {
                img class="big-sticker" src={ "/files/stickers/" (sticker.id) "/thumbnail.png" };
                div class="sticker-information" {

                "Tags: "
                div class="tag-container" {
                    @for tag in &tags {
                        (tag_list_item(&data.tag_manager, tag, None))
                    }
                }
                h1 {
                    "Sticker from set " (set_title)
                }
                div {

                            a href={ "/set/" (set.id) } {
                                "open set"
                            }

                }
                div {
                            "Emoji"
                            @if let Some(emoji) = &emoji {
                                (emoji_list_item(emoji, None))
                            }

                }
                div {

                            "Animation: " (sticker_type)
                }
                }
            }
            }


            h2 {

                        "Same Set Stickers"

            }
            div class="grid" {
                @for sticker in &set_stickers {
                    (sticker_list_item(&sticker.id))
                }
            }

            h2 {
                        "Similar Embedding"
            }

            @if let Some(similar_embedding) = &similar_embedding {
                div class="grid" {
                    @for sticker in similar_embedding {
                        (sticker_list_item(&sticker.id))
                    }
                }
            } @else {
                p { "Similar stickers aren't ready yet, reload in a minute." }
            }

                        div {
                            "duplicates exist in these sets"
            div class="set-grid" {
                @for set in &other_sets {
                    (sticker_set_list_item(&set.id))
                }
            }
                        }
        }
    };

    Ok(page(&host, title, desc, lang, content))
}

pub async fn not_found() -> impl Responder {
    (
        html! {
            html lang="en" {
                head {
                    meta charset=(strings::UTF8);
                    title { (strings::NOT_FOUND_TITLE) }
                    meta name=(strings::VIEWPORT) content=(strings::VIEWPORT_CONTENT);
                    style { (strings::NOT_FOUND_STYLE) }
                }
                body {
                    h1 { (strings::NOT_FOUND_TITLE) }
                    p { (strings::NOT_FOUND_MESSAGE) }
                }
                (PreEscaped(strings::NOT_FOUND_COMMENT))
            }
        },
        actix_web::http::StatusCode::NOT_FOUND,
    )
}

#[derive(Deserialize)]
struct SearchTagsForm {
    name: String,
}

fn body(content: Markup) -> Markup {
    html! {
        body hx-boost="true" {
            div #loading {}
            (content)
            script src="/assets/js/vendor/htmx.min.js" {}
            script src="/assets/js/main.js" {}
        }
    }
}

fn head(title: &str, desc: &str, url: &str) -> Markup {
    html! {
        head {
            meta charset=(strings::UTF8);
            title { (title) }
            meta name=(strings::DESCRIPTION) content=(desc);
            meta name=(strings::VIEWPORT) content=(strings::VIEWPORT_CONTENT);
            meta property="og:title" content=(title);
            meta property="og:type" content=(strings::WEBSITE);
            meta property="og:url" content=(url);
            meta property="og:image" content="";
            link rel="manifest" href="site.webmanifest";
            link rel="apple-touch-icon" href="icon.png";
            link rel="stylesheet" href="/assets/css/normalize.css";
            link rel="stylesheet" href="/assets/css/main.css";
            meta name="theme-color" content="#fafafa";
            meta name="rating" content="adult";
        }
    }
}

pub fn page(host: &str, title: &str, desc: &str, lang: &str, content: Markup) -> Markup {
    html! {
        (DOCTYPE)
        html class="no-js" lang=(lang) {
            (head(title, desc, host))
            (body(content))
        }
    }
}

mod strings {

    pub static DESCRIPTION: &str = "description";
    pub static NOT_FOUND_COMMENT: &str =
        "<!-- IE needs 512+ bytes: https://docs.microsoft.com/archive/blogs/ieinternals/friendly-http-error-pages -->";
    pub static NOT_FOUND_MESSAGE: &str = "Sorry, but the page you were trying to view does not exist.";
    pub static NOT_FOUND_STYLE: &str = "
            * {
                line-height: 1.2;
                margin: 0;
            }

            html {
                color: #888;
                display: table;
                font-family: sans-serif;
                height: 100%;
                text-align: center;
                width: 100%;
            }

            body {
                display: table-cell;
                vertical-align: middle;
                margin: 2em auto;
            }

            h1 {
                color: #555;
                font-size: 2em;
                font-weight: 400;
            }

            p {
                margin: 0 auto;
                width: 280px;
            }

            @media only screen and (max-width: 280px) {

            body,
            p {
                width: 95%;
            }

            h1 {
                font-size: 1.5em;
                margin: 0 0 0.3em;
            }

            }";
    pub static NOT_FOUND_TITLE: &str = "Page Not Found";
    pub static UTF8: &str = "utf-8";
    pub static VIEWPORT: &str = "viewport";
    pub static VIEWPORT_CONTENT: &str = "width=device-width, initial-scale=1.0, maximum-scale=1.0, user-scalable=0";
    pub static WEBSITE: &str = "website";
}

#[get("/tag/{tagId}")]
async fn tag_page(tag_id: Path<String>, data: Data<AppState>, req: HttpRequest) -> Result<impl Responder, BotError> {
    let tag_id = tag_id.into_inner();
    let stickers = data
        .services
        .edge
        .find_stickers(vec![tag_id.clone()], data.config.default_blacklist.clone(), vec![], 100, 0, Order::LatestFirst)
        .await?;
    let emojis = data
        .lift_service
        .suggest_emojis_for_tag(tag_id.clone())?
        .into_iter()
        .take(10)
        .collect_vec();

    let host = format!("{}", req.uri());
    let title = &data.config.bot_display_name;
    let desc = "Hi there";
    let lang = "en";

    let content = html! {
        #content {
            h1 {
                "Tag "
                (tag_id)
            }

            "Recommended Emojis:"
                div class="tag-container" {
                    @for emoji in &emojis {
                        (emoji_list_item(&emoji.tag, Some(format!("{:.2}", emoji.score))))
                    }
        }

                            h2 {
                                "Stickers tagged with this tag"
                            }

            div class="grid" {
                @for sticker in &stickers {
                    (sticker_list_item(&sticker.id))
                }
            }
        }
    };

    Ok(page(&host, title, desc, lang, content))
}

#[get("/emoji/{emoji}")]
async fn emoji_page(emoji: Path<String>, data: Data<AppState>, req: HttpRequest) -> Result<impl Responder, BotError> {
    let emoji = emoji.into_inner();
    let emoji = parse_first_emoji(&emoji)
        .0
        .ok_or_else(|| crate::bot::not_found(format!("emoji {emoji}")))?;
    let stickers = data
        .services
        .edge
        .find_stickers(
            vec![],
            data.config.default_blacklist.clone(),
            vec![emoji.to_string_without_variant()],
            100,
            0,
            Order::LatestFirst,
        )
        .await?;
    let tags = data
        .lift_service
        .suggest_tags_for_emoji(emoji.clone())?
        .into_iter()
        .take(10)
        .collect_vec();

    let host = format!("{}", req.uri());
    let title = &data.config.bot_display_name;
    let desc = "Hi there";
    let lang = "en";

    let content = html! {
        #content {
            h1 {
                "Emoji "
                (emoji.to_string_with_variant())
                @match emoji.name() {
                    Some(name) => {" (" (name) ")"},
                    None => ""
                }
            }


            "Recommended Tags:"
                div class="tag-container" {
                    @for tag in &tags {
                        (tag_list_item(&data.tag_manager, &tag.tag, Some(format!("{:.2}", tag.score))))
                    }
                }

                            h2 {

                                "Stickers using this emoji"
                            }


            div class="grid" {
                @for sticker in &stickers {
                    (sticker_list_item(&sticker.id))
                }
            }
        }
    };

    Ok(page(&host, title, desc, lang, content))
}

#[get("/set/{setId}/timeline")]
async fn sticker_set_timeline_page(
    set_id: Path<StickerSetId>,
    data: Data<AppState>,
    req: HttpRequest,
) -> Result<impl Responder, BotError> {
    let set_id = set_id.into_inner();
    let set = data
        .database
        .get_sticker_set_by_id(&set_id)
        .await?
        .ok_or_else(|| crate::bot::not_found(format!("sticker set {set_id}")))?;
    let now = chrono::Utc::now().naive_utc();
    let stickers = data
        .without_blacklisted(data.database.get_all_stickers_in_set(&set_id).await?)
        .await?;
    let groups = group_by_time(stickers, |sticker| sticker.created_at, |at| format_relative_time(at, now))
        .map(|(_, groups)| groups)
        .unwrap_or_default();
    let r = groups
        .into_iter()
        .map(|(header, stickers)| TimelineItem {
            header,
            content: html! {

            div class="grid" {
                @for sticker in &stickers {
                    (sticker_list_item(&sticker.id))
                }
            }
            },
        })
        .collect_vec();

    let host = format!("{}", req.uri());
    let title = &data.config.bot_display_name;
    let desc = "Hi there";
    let lang = "en";
    let set_title = set.title_or_id();

    let content = html! {
        #content {
            h1 {
                (set_title) " Timeline"
            }

            (timeline(&r,true, Some(html! { "Set first seen" })))
        }
    };

    Ok(page(&host, title, desc, lang, content))
}

pub struct TimelineItem {
    pub header: String,
    pub content: Markup,
}

pub fn timeline(items: &[TimelineItem], wrap_with_div: bool, last_header: Option<Markup>) -> Markup {
    let timeline_items = html! {
    @for timeline_item in items {
                       div class="timeline-section" {
                           div class="timeline-section-header" {
                               div class="timeline-dot" {}
                               h2 {
                                   (timeline_item.header)
                               }
                           }
                           div class="timeline-section-body" {
                               div class="timeline-bar" {}
                               div class="timeline-content" {
                                   (timeline_item.content)
                               }
                           }
                       }
                   }
                   @match last_header {
                       Some(last_header) =>
                               div class="timeline-section" {
                       div class="timeline-section-header" {
                           div class="timeline-dot" {}
                           h2 {
                               (last_header)
                           }
                       }
                   },
                       None => ""
                   }
       };
    if wrap_with_div {
        html! {
                div class="timeline" {

                   (timeline_items)
                }
        }
    } else {
        timeline_items
    }
}

pub fn sticker_set_grid(sets: Vec<StickerSet>) -> Markup {
    html! {

            div class="set-grid" {
                @for set in &sets {
                    (sticker_set_list_item(&set.id))
                }
            }
    }
}

pub fn sticker_grid(stickers: Vec<Sticker>) -> Markup {
    html! {

                div class="grid" {
                    @for sticker in &stickers {
                        (sticker_list_item(&sticker.id))
                    }
                }
    }
}

pub fn infinite_scroll_trigger(url: impl Into<String>, swap_target: impl Into<String>) -> Markup {
    html! {
        div class="infinite-scroll-trigger" hx-get={(url.into())} hx-trigger="revealed" hx-swap="outerHTML" hx-indicator="body" hx-target={(swap_target.into())} {}
    }
}

#[get("/timeline/stickers")]
async fn sticker_timeline_page(data: Data<AppState>, req: HttpRequest) -> Result<impl Responder, BotError> {
    let host = format!("{}", req.uri());
    let title = &data.config.bot_display_name;
    let desc = "Hi there";
    let lang = "en";

    let stickers = data
        .database
        .get_latest_stickers(100, chrono::Utc::now().naive_utc(), data.config.default_blacklist.clone())
        .await?;
    let Some((after, groups)) =
        group_by_time(stickers, |sticker| sticker.created_at, |at| at.format("%B %-d, %Y ~%l %P").to_string())
    else {
        return Ok(page(&host, title, desc, lang, html! {"End"}));
    };
    let r = groups
        .into_iter()
        .map(|(header, stickers)| TimelineItem { header, content: sticker_grid(stickers) })
        .collect_vec();

    let content = html! {
            h1 { " Timeline" }

            (timeline(&r,true, Some(html! {
            "End?"
            (infinite_scroll_trigger(format!("/fragment/timeline/stickers/{}", after.and_utc().timestamp()), "closest .timeline-section"))
        })))
    };

    Ok(page(&host, title, desc, lang, content))
}

#[get("/timeline/stickers/{after}")]
async fn sticker_timeline_page_fragment(after: Path<i64>, data: Data<AppState>) -> Result<impl Responder, BotError> {
    let after = after.into_inner();
    let after = DateTime::from_timestamp(after, 0)
        .ok_or_else(|| crate::bot::not_found(format!("time {after}")))?
        .naive_utc();
    let stickers = data
        .database
        .get_latest_stickers(100, after, data.config.default_blacklist.clone())
        .await?;
    let Some((after, groups)) =
        group_by_time(stickers, |sticker| sticker.created_at, |at| at.format("%B %-d, %Y ~%l %P").to_string())
    else {
        return Ok(html! {"End"});
    };
    let r = groups
        .into_iter()
        .map(|(header, stickers)| TimelineItem { header, content: sticker_grid(stickers) })
        .collect_vec();

    Ok(timeline(
        &r,
        false,
        Some(html! {
            "End?"
            (infinite_scroll_trigger(format!("/fragment/timeline/stickers/{}", after.and_utc().timestamp()), "closest .timeline-section"))
        }),
    ))
}

#[get("/emojis")]
async fn emojis_page(data: Data<AppState>, req: HttpRequest) -> Result<impl Responder, BotError> {
    let emojis = data.database.get_most_used_emojis(PAGE_SIZE, 0).await?;
    if emojis.is_empty() {
        return Ok(html! {""});
    }

    let host = format!("{}", req.uri());
    let title = &data.config.bot_display_name;
    let desc = "Hi there";
    let lang = "en";

    let content = html! {
            h1 {
                " Emojis"
            }

                div class="tag-container" {
                    @for emoji in &emojis {
                        (emoji_list_item(&emoji.0, Some(format!("{}", emoji.1))))
                    }
            (infinite_scroll_trigger("/fragment/emojis/1", "this"))
        }


    };

    Ok(page(&host, title, desc, lang, content))
}

#[get("/emojis/{page}")]
async fn emojis_page_fragment(page: Path<i64>, data: Data<AppState>) -> Result<impl Responder, BotError> {
    let page = page.into_inner();
    let emojis = data.database.get_most_used_emojis(PAGE_SIZE, page * PAGE_SIZE).await?;
    if emojis.is_empty() {
        return Ok(html! {""});
    }

    let content = html! {
                    @for emoji in &emojis {
                        (emoji_list_item(&emoji.0, Some(format!("{}", emoji.1))))
                    }
            (infinite_scroll_trigger(format!("/fragment/emojis/{}", page + 1), "this"))

    };

    Ok(content)
}

#[get("/timeline/sets")]
async fn set_timeline_page(data: Data<AppState>, req: HttpRequest) -> Result<impl Responder, BotError> {
    let sets = data
        .database
        .get_latest_sticker_sets(100, chrono::Utc::now().naive_utc())
        .await?;
    let Some((after, groups)) = group_by_time(sets, |set| set.created_at, |at| at.format("%B %-d, %Y").to_string())
    else {
        return Ok(html! {"End"});
    };
    let r = groups
        .into_iter()
        .map(|(header, stickers)| TimelineItem {
            header,
            content: sticker_set_grid(stickers),
        })
        .collect_vec();

    let host = format!("{}", req.uri());
    let title = &data.config.bot_display_name;
    let desc = "Hi there";
    let lang = "en";

    let content = html! {
            h1 { " Timeline" }

            (timeline(&r,true, Some(html! {
            "End?"
            (infinite_scroll_trigger(format!("/fragment/timeline/sets/{}", after.and_utc().timestamp()), "closest .timeline-section"))
        })))
    };

    Ok(page(&host, title, desc, lang, content))
}

#[get("/timeline/sets/{after}")]
async fn set_timeline_page_fragment(after: Path<i64>, data: Data<AppState>) -> Result<impl Responder, BotError> {
    let after = after.into_inner();
    let after = DateTime::from_timestamp(after, 0)
        .ok_or_else(|| crate::bot::not_found(format!("time {after}")))?
        .naive_utc();
    let sets = data.database.get_latest_sticker_sets(100, after).await?;
    let Some((after, groups)) = group_by_time(sets, |set| set.created_at, |at| at.format("%B %-d, %Y").to_string())
    else {
        return Ok(html! {"End"});
    };
    let r = groups
        .into_iter()
        .map(|(header, stickers)| TimelineItem {
            header,
            content: sticker_set_grid(stickers),
        })
        .collect_vec();

    Ok(timeline(
        &r,
        false,
        Some(html! {
            "End?"
            (infinite_scroll_trigger(format!("/fragment/timeline/sets/{}", after.and_utc().timestamp()), "closest .timeline-section"))
        }),
    ))
}

#[get("/tags")]
async fn tags_page(data: Data<AppState>, req: HttpRequest) -> Result<impl Responder, BotError> {
    let tags = data.database.get_popular_tags(PAGE_SIZE, 0).await?;
    if tags.is_empty() {
        return Ok(html! {""});
    }

    let host = format!("{}", req.uri());
    let title = &data.config.bot_display_name;
    let desc = "Hi there";
    let lang = "en";

    let content = html! {
            h1 {
                "Tags"
            }

                div class="tag-container" {
                    @for tag in &tags {
                        (tag_list_item(&data.tag_manager, &tag.name, Some(tag.count.to_string())))
                    }
            (infinite_scroll_trigger("/fragment/tags/1", "this"))
        }


    };

    Ok(page(&host, title, desc, lang, content))
}

#[get("/tags/{page}")]
async fn tags_page_fragment(page: Path<i64>, data: Data<AppState>) -> Result<impl Responder, BotError> {
    let page = page.into_inner();
    let tags = data.database.get_popular_tags(PAGE_SIZE, page * PAGE_SIZE).await?;
    if tags.is_empty() {
        return Ok(html! {""});
    }

    let content = html! {
                    @for tag in &tags {
                        (tag_list_item(&data.tag_manager, &tag.name, Some(tag.count.to_string())))
                    }
            (infinite_scroll_trigger(format!("/fragment/tags/{}", page + 1), "this"))

    };

    Ok(content)
}
