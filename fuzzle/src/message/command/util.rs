use std::str::FromStr;

use regex::Regex;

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
    args.split(' ')
        .collect::<Vec<_>>()
        .try_into()
        .ok()
        .ok_or(CommandError::InvalidArguments)
}

pub fn parse_arg<T: FromStr>(arg: &str) -> Result<T, CommandError> {
    arg.parse().ok().ok_or(CommandError::InvalidArguments)
}

#[must_use]
pub fn fix_underline_command_separator_and_normalize(text: &str) -> String {
    let re = Regex::new(r"^/([A-Za-z]+)_").expect("static regex to compile");
    re.replace(text, "/$1 ").trim().to_string()
}
