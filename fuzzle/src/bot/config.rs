use std::{fmt::Display, path::PathBuf, str::FromStr};

use telegram::UserId;

use db::StickerId;

#[derive(Clone)]
pub struct Config {
    pub cache_dir_path: String,
    pub db_file_path: String,

    pub e621_min_post_count: i64,
    pub e621_min_post_count_character: i64,
    pub public_tag_min_votes: i64,
    pub tag_model_votes: bool,
    pub tag_model_sure_no_votes: bool,
    pub tag_sure_yes_precision: f64,
    pub tag_likely_yes_precision: f64,
    pub tag_sure_no_precision: f64,
    pub tag_negatives_min_yes_tags: usize,
    pub tag_soft_negative_weight: f32,
    pub tag_extra_sample_weight: f32,
    pub user_trust_weighting: bool,
    pub held_out_set_share: f64,
    pub training_hour_utc: u32,
    pub classifier_hidden_size: usize,
    pub classifier_patience: usize,
    pub classifier_max_epochs: usize,
    pub ban_precision: f64,
    pub visible_ban_recall: f64,
    pub hide_precision: f64,
    pub moderation_live_share: bool,
    pub set_ban_share: f64,
    pub set_early_ban_min_scored: i64,
    pub set_early_ban_share: f64,
    pub db_pool_size: usize,
    pub update_workers: usize,

    pub bot_display_name: String,
    pub greeting_sticker_id: Option<StickerId>,
    pub default_blacklist: Vec<String>,

    pub inference_url: Option<String>,
    pub edge_dir_path: Option<String>,
    pub external_telegram_service_base_url: Option<String>,

    pub domain_name: String,
    pub http_listen_address: String,
    pub admin_http_listen_address: String,

    pub admin_telegram_user_id: UserId,
    pub telegram_bot_token: String,
    pub telegram_api_url: String,
    pub telegram_bot_username: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("FUZZLE_{0} is not set")]
    Missing(&'static str),
    #[error("FUZZLE_{0} is invalid: {1}")]
    Invalid(&'static str, String),
}

fn optional<T: FromStr<Err: Display>>(name: &'static str) -> Result<Option<T>, ConfigError> {
    match std::env::var(format!("FUZZLE_{name}")) {
        Ok(value) => value
            .parse()
            .map(Some)
            .map_err(|err: T::Err| ConfigError::Invalid(name, err.to_string())),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(err) => Err(ConfigError::Invalid(name, err.to_string())),
    }
}

fn required<T: FromStr<Err: Display>>(name: &'static str) -> Result<T, ConfigError> {
    optional(name)?.ok_or(ConfigError::Missing(name))
}

fn or<T: FromStr<Err: Display>>(name: &'static str, default: T) -> Result<T, ConfigError> {
    Ok(optional(name)?.unwrap_or(default))
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Ok(Self {
            cache_dir_path: required("CACHE_DIR_PATH")?,
            db_file_path: required("DB_FILE_PATH")?,
            e621_min_post_count: or("E621_MIN_POST_COUNT", 300)?,
            e621_min_post_count_character: or("E621_MIN_POST_COUNT_CHARACTER", 1000)?,
            public_tag_min_votes: or("PUBLIC_TAG_MIN_VOTES", 1)?,
            tag_model_votes: or("TAG_MODEL_VOTES", false)?,
            tag_model_sure_no_votes: or("TAG_MODEL_SURE_NO_VOTES", false)?,
            tag_sure_yes_precision: or("TAG_SURE_YES_PRECISION", 0.95)?,
            tag_likely_yes_precision: or("TAG_LIKELY_YES_PRECISION", 0.70)?,
            tag_sure_no_precision: or("TAG_SURE_NO_PRECISION", 0.99)?,
            tag_negatives_min_yes_tags: or("TAG_NEGATIVES_MIN_YES_TAGS", 5)?,
            tag_soft_negative_weight: or("TAG_SOFT_NEGATIVE_WEIGHT", 0.3)?,
            tag_extra_sample_weight: or("TAG_EXTRA_SAMPLE_WEIGHT", 0.3)?,
            user_trust_weighting: or("USER_TRUST_WEIGHTING", false)?,
            held_out_set_share: or("HELD_OUT_SET_SHARE", 0.3)?,
            training_hour_utc: or("TRAINING_HOUR_UTC", 3)?,
            classifier_hidden_size: or("CLASSIFIER_HIDDEN_SIZE", 1024)?,
            classifier_patience: or("CLASSIFIER_PATIENCE", 10)?,
            classifier_max_epochs: or("CLASSIFIER_MAX_EPOCHS", 300)?,
            ban_precision: or("BAN_PRECISION", 0.99)?,
            visible_ban_recall: or("VISIBLE_BAN_RECALL", 0.98)?,
            hide_precision: or("HIDE_PRECISION", 0.9)?,
            moderation_live_share: or("MODERATION_LIVE_SHARE", false)?,
            set_ban_share: or("SET_BAN_SHARE", 0.5)?,
            set_early_ban_min_scored: or("SET_EARLY_BAN_MIN_SCORED", 11)?,
            set_early_ban_share: or("SET_EARLY_BAN_SHARE", 0.85)?,
            db_pool_size: or("DB_POOL_SIZE", 8)?,
            update_workers: or("UPDATE_WORKERS", 64)?,
            bot_display_name: required("BOT_DISPLAY_NAME")?,
            // sticker from the set t.me/addstickers/FuzzleBot
            greeting_sticker_id: Some(or("GREETING_STICKER_ID", StickerId::new("AgADbRIAAhZaEFI"))?),
            default_blacklist: optional::<String>("DEFAULT_BLACKLIST")?.map_or_else(
                || {
                    ["meta_sticker", "gore", "scat", "irrelevant_content", "young"]
                        .map(String::from)
                        .to_vec()
                },
                |list| list.split(',').map(String::from).collect(),
            ),
            inference_url: optional("INFERENCE_URL")?,
            edge_dir_path: optional("EDGE_DIR_PATH")?,
            external_telegram_service_base_url: optional("EXTERNAL_TELEGRAM_SERVICE_BASE_URL")?,
            domain_name: or("DOMAIN_NAME", "fuzzle-bot.avoonix.com".to_string())?,
            http_listen_address: required("HTTP_LISTEN_ADDRESS")?,
            admin_http_listen_address: required("ADMIN_HTTP_LISTEN_ADDRESS")?,
            admin_telegram_user_id: UserId::try_from(required::<i64>("ADMIN_TELEGRAM_USER_ID")?)
                .map_err(|err| ConfigError::Invalid("ADMIN_TELEGRAM_USER_ID", err.to_string()))?,
            telegram_bot_token: required("TELEGRAM_BOT_TOKEN")?,
            telegram_api_url: or("TELEGRAM_API_URL", "https://api.telegram.org".to_string())?,
            telegram_bot_username: required("TELEGRAM_BOT_USERNAME")?,
        })
    }

    #[must_use]
    pub fn training_options(&self) -> classifier::Options {
        classifier::Options {
            hidden: self.classifier_hidden_size,
            patience: self.classifier_patience,
            max_epochs: self.classifier_max_epochs,
            ..Default::default()
        }
    }

    #[must_use]
    pub const fn get_admin_user_id(&self) -> UserId {
        self.admin_telegram_user_id
    }

    #[must_use]
    pub fn db(&self) -> PathBuf {
        self.db_file_path.clone().into()
    }

    #[must_use]
    pub fn tag_cache(&self) -> PathBuf {
        format!("{}/tags", self.cache_dir_path).into()
    }
}
