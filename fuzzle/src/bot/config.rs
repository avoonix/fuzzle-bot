use std::path::PathBuf;

use serde::Deserialize;
use telegram::UserId;

use crate::util::StickerId;

#[derive(Deserialize, Clone)]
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
    pub held_out_set_share: f64,
    pub training_hour_utc: u32,
    pub classifier_hidden_size: usize,
    pub classifier_patience: usize,
    pub classifier_max_epochs: usize,
    pub ban_precision: f64,
    pub visible_ban_recall: f64,
    pub hide_precision: f64,
    pub set_ban_share: f64,
    pub set_early_ban_min_scored: i64,
    pub set_early_ban_share: f64,
    pub db_pool_size: usize,

    pub bot_display_name: String, // TODO: use this instead of hardcoding
    pub greeting_sticker_id: Option<StickerId>,
    pub default_blacklist: Vec<String>,
    pub is_readonly: bool,

    pub vector_db_url: String,
    pub inference_url: Option<String>,
    pub edge_dir_path: Option<String>,
    pub external_telegram_service_base_url: Option<String>,

    pub domain_name: String,
    pub http_listen_address: String,
    pub admin_http_listen_address: String, // TODO: set this env var

    pub admin_telegram_user_id: UserId,
    pub telegram_bot_token: String,
    pub telegram_api_url: String,
    pub telegram_bot_username: String,
}

impl Config {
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
