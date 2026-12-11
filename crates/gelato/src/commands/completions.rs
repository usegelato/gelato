use clap::CommandFactory;
use clap_complete::Shell;

use crate::cli::Cli;

/// `completions <shell>`: prints a shell completion script to stdout.
pub fn run(shell: Shell) {
    let mut cmd = Cli::command();
    clap_complete::generate(shell, &mut cmd, "gelato", &mut std::io::stdout());
}
