mod admin;
mod hidden;
mod privacy;
mod start_parameter;
mod user;
mod util;

pub use start_parameter::StartParameter;

pub use admin::AdminCommand;
pub use hidden::{HiddenCommand, set_tag_id};
pub use privacy::*;
pub use user::{RegularCommand, send_database_export_to_chat, send_sticker_with_tag_input};
pub use util::*;

pub fn list_visible_admin_commands() -> Vec<telegram::BotCommand> {
    bot_commands(RegularCommand::COMMANDS.iter().chain(AdminCommand::COMMANDS))
}

pub fn list_visible_user_commands() -> Vec<telegram::BotCommand> {
    bot_commands(RegularCommand::COMMANDS)
}

fn bot_commands<'a>(commands: impl IntoIterator<Item = &'a (&'a str, &'a str)>) -> Vec<telegram::BotCommand> {
    commands
        .into_iter()
        .map(|(name, description)| telegram::BotCommand {
            command: format!("/{name}"),
            description: description.to_string(),
        })
        .collect()
}

pub fn admin_command_description() -> String {
    describe_commands("Admin commands", AdminCommand::COMMANDS)
}

pub fn user_command_description() -> String {
    describe_commands("Supported commands", RegularCommand::COMMANDS)
}

fn describe_commands(title: &str, commands: &[(&str, &str)]) -> String {
    let lines = commands
        .iter()
        .map(|(name, description)| format!("/{name} — {description}"));
    format!("{title}\n\n{}", lines.collect::<Vec<_>>().join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_commands_parse() {
        for (name, _) in RegularCommand::COMMANDS {
            assert!(RegularCommand::parse(&format!("/{name}"), "bot").is_ok(), "{name}");
        }
        for (name, _) in AdminCommand::COMMANDS {
            assert!(AdminCommand::parse(&format!("/{name}"), "bot").is_ok(), "{name}");
        }
    }
}
