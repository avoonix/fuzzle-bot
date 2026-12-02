use std::str::FromStr;

use regex::Regex;

use crate::util::StickerId;

#[derive(Debug)]
pub enum CommandError {
    Unknown(String),
    InvalidArguments,
}

pub fn split_command<'a>(text: &'a str, bot_username: &str) -> Result<(&'a str, &'a str), CommandError> {
    let (command, args) = text.split_once(' ').unwrap_or((text, ""));
    let mut command = command.split('@');
    let name = command.next().unwrap_or_default();
    match command.next() {
        Some(bot) if !bot.eq_ignore_ascii_case(bot_username) => Err(CommandError::InvalidArguments),
        _ => Ok((name.strip_prefix('/').unwrap_or(name), args)),
    }
}

pub fn split_args<const N: usize>(args: &str) -> Result<[&str; N], CommandError> {
    args.split(' ').collect::<Vec<_>>().try_into().map_err(|_| CommandError::InvalidArguments)
}

pub fn parse_arg<T: FromStr>(arg: &str) -> Result<T, CommandError> {
    arg.parse().map_err(|_| CommandError::InvalidArguments)
}

#[must_use]
pub fn fix_underline_command_separator_and_normalize(text: &str) -> String {
    let re = Regex::new(r"^/([A-Za-z]+)_").expect("static regex to compile");
    re.replace(text, "/$1 ").trim().to_string()
}

/// "-" is not recognized as part of a command
/// only a-zA-Z0-9_ is allowed
#[must_use]
pub fn escape_sticker_unique_id_for_command(sticker_unique_id: &StickerId) -> String {
    sticker_unique_id.replace('-', "_uwu_") // lets hope this never occurs in a sticker id; alternative would be to give stickers integer ids in the database
}

#[must_use]
pub fn unescape_sticker_unique_id_from_command(sticker_unique_id: &str) -> StickerId {
    sticker_unique_id.replace("_uwu_", "-").into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn escape_unescape(text: &str) {
        assert_eq!(
            text,
            &unescape_sticker_unique_id_from_command(&escape_sticker_unique_id_for_command(&StickerId::from(text))).to_string()
        )
    }

    #[test]
    fn test_escape_unescape() {
        escape_unescape("asdf");
        escape_unescape("as-d-f");
        escape_unescape("as_d-f");
        escape_unescape("as__d-f");
        escape_unescape("as_-_d-f");
        escape_unescape("as_-df");
        escape_unescape("as-_df");
        escape_unescape("as--df");
        escape_unescape("as___df");
        escape_unescape("as---df");
    }
}
