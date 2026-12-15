use std::error::Error;
use std::io;

use silent_bench::report::cli::{parse_args, ParseAction, HELP};
use silent_bench::report::model::EntryStatus;
use silent_bench::report::runner;

fn main() -> Result<(), Box<dyn Error>> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let action =
        parse_args(&raw).map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
    match action {
        ParseAction::Help => {
            println!("{HELP}");
            Ok(())
        }
        ParseAction::Run(config) => {
            let report = runner::run(&config).map_err(io::Error::other)?;
            for entry in &report.entries {
                println!("{}: {}", entry.name, entry.status.as_str());
            }
            for warning in &report.warnings {
                eprintln!("warning: {warning}");
            }
            println!(
                "report: {}/{}",
                report.config.out_dir.display(),
                runner::REPORT_MARKDOWN
            );
            println!(
                "json:   {}/{}",
                report.config.out_dir.display(),
                runner::REPORT_JSON
            );
            if !report.entries.is_empty()
                && report
                    .entries
                    .iter()
                    .all(|entry| entry.status == EntryStatus::Skipped)
            {
                return Err(io::Error::other("all binaries were skipped").into());
            }
            let failed = report
                .entries
                .iter()
                .filter(|entry| {
                    entry.status == EntryStatus::Failed || entry.status == EntryStatus::Partial
                })
                .count();
            if failed > 0 {
                return Err(io::Error::other(format!(
                    "{failed} entries failed or were partial; see report"
                ))
                .into());
            }
            Ok(())
        }
    }
}
