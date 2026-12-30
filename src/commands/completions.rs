//! Implementation of the `completions` subcommand.

use std::io;
use std::io::Write as _;

use clap::Command;
use clap::Parser;
use clap_complete::Shell;
use clap_complete::generate;

use crate::commands::CommandResult;

#[allow(missing_docs, clippy::missing_docs_in_private_items)]
pub(crate) mod dynamic;

/// Arguments for the `completions` subcommand.
#[derive(Parser, Debug)]
#[command(author, version, about)]
pub struct Args {
    /// The shell to generate completions for.
    #[arg(value_enum)]
    shell: Shell,
}

/// The main function for the `completions` subcommand.
pub async fn completions(args: Args, cmd: &mut Command) -> CommandResult<()> {
    generate(
        args.shell,
        cmd,
        cmd.get_name().to_string(),
        &mut io::stdout(),
    );
    if args.shell == Shell::Bash {
        io::stdout()
            .write_all(include_bytes!("completions/bash.bash"))
            .map_err(anyhow::Error::from)?;
    }
    Ok(())
}
