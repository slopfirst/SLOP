mod build;
#[allow(dead_code)] // Used by subcommands ported in later issues.
mod config;
mod devices;
mod emu;
#[allow(dead_code)] // Used by subcommands ported in later issues.
mod exit;
mod generate;
mod hw;
mod json_out;
mod larp;
mod ledger;
mod mcp;
mod ota;
#[allow(dead_code)] // Used by subcommands ported in later issues.
mod proc;
mod prove;
mod quint;
mod replay;
mod report;
mod usage;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};

use config::QuintSettings;

#[derive(Parser)]
#[command(name = "slop", version, about = "Spec, Logic, Observe, Prove")]
pub struct Cli {
    /// System spec to use instead of the one in slop.toml
    #[arg(long, global = true, value_name = "FILE")]
    pub spec: Option<PathBuf>,

    /// Manifest to read [default: the nearest slop.toml in this or a parent directory]
    #[arg(long, global = true, value_name = "FILE")]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Cmd,
}

#[derive(Subcommand)]
pub enum Cmd {
    /// Typecheck the spec, run its tests and check the invariant
    Check {
        #[command(flatten)]
        run: RunArgs,
        /// Run bounded exhaustive model checking (`quint verify` / Apalache, needs JDK 21+)
        #[arg(long, alias = "verify")]
        exhaustive: bool,
        /// Show the full Quint output
        #[arg(short, long)]
        verbose: bool,
        /// Print the verdict as one JSON object on stdout
        #[arg(long)]
        json: bool,
    },
    /// Write a trace that violates the invariant, and its LARP script, to quint/traces/<system folder>/
    Trace {
        #[command(flatten)]
        run: RunArgs,
        /// Write only the LARP script of this ITF trace, from the spec that made it
        #[arg(long, value_name = "ITF", conflicts_with_all = ["max_samples", "max_steps", "seed", "out"])]
        itf: Option<PathBuf>,
        /// Write the ITF trace to this path [default: quint/traces/<system folder>/<spec name>[.<--invariant>].itf.json]
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
        /// Print the verdict as one JSON object on stdout
        #[arg(long)]
        json: bool,
    },
    /// Prove an invariant with Lean through Quint's Veil backend (beta)
    Prove {
        /// Invariant to prove [default: prove.invariant or invariant in slop.toml]
        #[arg(long, value_name = "NAME")]
        invariant: Option<String>,
        /// Lean proof file checked with `quint verify --backend=veil --proofs`
        #[arg(long, value_name = "FILE")]
        proofs: Option<PathBuf>,
        /// Check `--inductive-invariant` with Veil's SMT backend (ignores prove.proofs)
        #[arg(long)]
        inductive: bool,
        /// Search for an inductive invariant with Veil `#updr` (`--synthesize-invariant`)
        #[arg(long)]
        synthesize: bool,
    },
    /// Check a custom KiCad board (ERC, DRC, parity, SVG export)
    Hw {
        #[command(subcommand)]
        command: HwCmd,
    },
    /// Write the logic of every node, the plant model and the diagrams
    Gen {
        /// Generate one node only
        #[arg(long, value_name = "NODE")]
        node: Option<String>,
        /// Fail if a committed generated file is stale
        #[arg(long)]
        check: bool,
        /// Print the verdict as one JSON object on stdout
        #[arg(long)]
        json: bool,
    },
    /// Build the firmware of a node or the bench, and copy the images to out/<node>/
    Build {
        #[arg(value_name = "NODE|bench")]
        target: String,
        /// Print the manifest, or the build errors, as one JSON object on stdout
        #[arg(long)]
        json: bool,
    },
    /// Boot the image in out/<node>/ in esp-emu and check that the app comes up
    Emu {
        #[arg(value_name = "NODE|bench")]
        target: String,
        /// Seconds to wait for the ready line in emu.toml
        #[arg(long, default_value_t = 60)]
        timeout: u32,
    },
    /// List serial ports and chip IDs
    Devices {
        /// Print discovered devices as JSON
        #[arg(long)]
        json: bool,
    },
    /// Replay a trace on the node logic
    Replay {
        #[command(subcommand)]
        command: ReplayCmd,
    },
    /// Replay a trace on the real boards through the bench
    Larp {
        /// LARP script, or the ITF trace next to it
        trace: PathBuf,
        /// Serial port of the bench board
        #[arg(long, value_name = "PORT")]
        bench: String,
        /// Fail with no_verdict unless every manifest node reports a matching firmware_sha256
        #[arg(long)]
        require_firmware_match: bool,
    },
    /// Tokens and estimated cost of agent sessions, per audit and audit round
    Usage(usage::UsageArgs),
    /// Send an app image to a node over its console port, into the running app
    Ota {
        /// Node name from slop.toml
        node: String,
        /// Serial port of the node, best a /dev/serial/by-id path
        #[arg(long, value_name = "PORT")]
        port: String,
        /// App image: the app .bin from the build, not merged.bin
        image: PathBuf,
        /// Print the board's log lines to stderr during the transfer
        #[arg(long)]
        log: bool,
    },
    /// Sign or verify the test report of one board
    Report {
        #[command(subcommand)]
        command: ReportCmd,
    },
    /// Serve the pipeline steps as MCP tools on stdio
    Mcp,
}

#[derive(Subcommand)]
pub enum HwCmd {
    /// Run KiCad ERC, DRC with schematic/PCB parity, and export SVGs
    Check {
        #[arg(value_name = "NODE")]
        node: String,
    },
}

#[derive(Subcommand)]
pub enum ReplayCmd {
    /// Run the trace on the node logic, built for this computer
    Host {
        trace: PathBuf,
        #[arg(long, value_name = "NODE")]
        node: String,
        /// Print the verdict as one JSON object on stdout
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub enum ReportCmd {
    /// Write and sign the report of one board
    Sign {
        #[arg(long, value_name = "NODE")]
        node: String,
        /// Ed25519 private key file outside the repo [default: ~/.config/slop/signing.key]
        #[arg(long, value_name = "FILE")]
        key: Option<PathBuf>,
        /// Write the signed report to this path [default: out/<node>/report.json]
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
        /// Board base MAC address [default: from out/boards.json]
        #[arg(long, value_name = "MAC")]
        chip_id: Option<String>,
        /// Trace outcome `<id>:<pass|fail>:<steps>[:<divergence>][:<test_level>]` (repeatable)
        #[arg(long = "trace", value_name = "SPEC")]
        traces: Vec<String>,
        /// Something not covered by this report (repeatable)
        #[arg(long = "not-tested", value_name = "TEXT")]
        not_tested: Vec<String>,
        /// Known risk carried by this build (repeatable)
        #[arg(long = "known-risk", value_name = "TEXT")]
        known_risks: Vec<String>,
    },
    /// Check a signed report
    Verify {
        /// Path to the signed report JSON [default: out/<node>/report.json]
        file: Option<PathBuf>,
        /// Node name from slop.toml (used when FILE is omitted)
        #[arg(long, value_name = "NODE")]
        node: Option<String>,
        /// Ed25519 public key file [default: ~/.config/slop/signing.pub]
        #[arg(long, value_name = "FILE")]
        pubkey: Option<PathBuf>,
    },
}

#[derive(Args)]
pub struct RunArgs {
    /// Simulation runs [default: quint.max_samples in slop.toml, else 10000]
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub max_samples: Option<u32>,
    /// Steps per run. Cover every timeout in the spec [default: quint.max_steps in slop.toml, else 100]
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub max_steps: Option<u32>,
    /// Seed for simulation. A fixed seed runs on one core [default: quint.seed in slop.toml, else random for `check` and 1 for `trace`]
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    pub seed: Option<u64>,
    /// Invariant to check [default: invariant in slop.toml]
    #[arg(long, value_name = "NAME", value_parser = clap::builder::NonEmptyStringValueParser::new())]
    pub invariant: Option<String>,
}

impl RunArgs {
    /// Loads the project, with `--invariant` in place of the one in slop.toml.
    pub fn project(&self, config: Option<&std::path::Path>) -> Result<config::Project> {
        let mut project = config::Project::load(config)?;
        if let Some(invariant) = &self.invariant {
            project.manifest.invariant.clone_from(invariant);
        }
        Ok(project)
    }

    pub fn settings(&self, base: QuintSettings) -> QuintSettings {
        QuintSettings {
            max_samples: self.max_samples.unwrap_or(base.max_samples),
            max_steps: self.max_steps.unwrap_or(base.max_steps),
            seed: self.seed.or(base.seed),
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let step = ledger::Step::start();
    let code = match run(&cli) {
        Ok(()) => exit::Code::Ok,
        Err(err) => {
            eprintln!("error: {err:#}");
            exit::code(&err)
        }
    };
    step.finish(code.as_u8());
    code.into()
}

fn run(cli: &Cli) -> Result<()> {
    // A new command adds an arm that calls `<module>::run(...)`.
    match &cli.command {
        Cmd::Check {
            run,
            exhaustive,
            verbose,
            json,
        } => quint::run_check(
            cli.config.as_deref(),
            cli.spec.as_deref(),
            run,
            *exhaustive,
            *verbose,
            *json,
        ),
        Cmd::Trace {
            run,
            itf: None,
            out,
            json,
        } => run_trace_cmd(
            cli.config.as_deref(),
            cli.spec.as_deref(),
            run,
            out.as_deref(),
            *json,
        ),
        Cmd::Trace {
            run,
            itf: Some(itf),
            json,
            ..
        } => run_trace_itf_cmd(cli.config.as_deref(), cli.spec.as_deref(), run, itf, *json),
        Cmd::Prove {
            invariant,
            proofs,
            inductive,
            synthesize,
        } => prove::run(&prove::ProveArgs {
            config: cli.config.as_deref(),
            spec: cli.spec.as_deref(),
            invariant: invariant.as_deref(),
            proofs: proofs.as_deref(),
            inductive: *inductive,
            synthesize: *synthesize,
        }),
        Cmd::Hw { command } => match command {
            HwCmd::Check { node } => hw::run_check(cli.config.as_deref(), node),
        },
        Cmd::Gen { node, check, json } => generate::run_cli(
            cli.config.as_deref(),
            cli.spec.as_deref(),
            node.as_deref(),
            *check,
            *json,
        ),
        Cmd::Build { target, json } => build::command(
            &config::Project::load(cli.config.as_deref())?,
            cli.spec.as_deref(),
            target,
            if *json {
                build::Output::Json
            } else {
                build::Output::Text
            },
        ),
        Cmd::Emu { target, timeout } => emu::command(
            &config::Project::load(cli.config.as_deref())?,
            target,
            *timeout,
        ),
        Cmd::Devices { json } => devices::run(cli.config.as_deref(), *json),
        Cmd::Replay { command } => match command {
            ReplayCmd::Host { trace, node, json } => replay::run_cli(
                cli.config.as_deref(),
                cli.spec.as_deref(),
                trace,
                node,
                *json,
            ),
        },
        Cmd::Larp {
            trace,
            bench,
            require_firmware_match,
        } => larp::run_cli(
            cli.config.as_deref(),
            cli.spec.as_deref(),
            trace.clone(),
            bench.clone(),
            *require_firmware_match,
        ),
        Cmd::Usage(args) => usage::run(args),
        Cmd::Ota {
            node,
            port,
            image,
            log,
        } => ota::command(
            &config::Project::load(cli.config.as_deref())?,
            node,
            port,
            image,
            *log,
        ),
        Cmd::Report { command } => match command {
            ReportCmd::Sign {
                node,
                key,
                out,
                chip_id,
                traces,
                not_tested,
                known_risks,
            } => report::run_sign(
                cli.config.as_deref(),
                &report::SignArgs {
                    node,
                    key: key.as_deref(),
                    out: out.as_deref(),
                    chip_id: chip_id.as_deref(),
                    traces,
                    not_tested,
                    known_risks,
                },
            ),
            ReportCmd::Verify { file, node, pubkey } => report::run_verify(
                cli.config.as_deref(),
                &report::VerifyArgs {
                    file: file.as_deref(),
                    node: node.as_deref(),
                    pubkey: pubkey.as_deref(),
                },
            ),
        },
        Cmd::Mcp => mcp::run(cli.config.as_deref(), cli.spec.as_deref()),
    }
}

fn run_trace_cmd(
    config: Option<&std::path::Path>,
    spec_override: Option<&std::path::Path>,
    run: &RunArgs,
    out: Option<&std::path::Path>,
    json: bool,
) -> Result<()> {
    if json {
        quint::set_quiet_stdout(true);
    }
    let result = larp::script::run_trace(config, spec_override, run, out);
    if json {
        let project = run.project(config).ok();
        let invariant = project.as_ref().map(|p| p.manifest.invariant.clone());
        let spec = project.as_ref().and_then(|p| p.spec(spec_override).ok());
        let spec_label = spec.as_ref().map(|s| generate::slash(s));
        let payload = match &result {
            Ok(()) => {
                let mut v = json_out::JsonVerdict::ok("trace", "violated");
                let itf_path = match (project.as_ref(), spec.as_ref()) {
                    (Some(p), Some(s)) => quint::trace_path(p, s, run, out).ok(),
                    _ => None,
                };
                if let Some(itf) = itf_path {
                    v = v.field("trace", serde_json::json!(generate::slash(&itf)));
                    if let (Some(p), Ok(script)) = (project.as_ref(), larp::script::path_for(&itf))
                        && p.root.join(&script).is_file()
                    {
                        v = v.field("script", serde_json::json!(generate::slash(&script)));
                    }
                }
                v
            }
            Err(err)
                if err
                    .downcast_ref::<quint::Verdict>()
                    .is_some_and(|v| v.outcome == quint::Outcome::Holds) =>
            {
                json_out::JsonVerdict::fail("trace", "holds", err)
            }
            Err(err) => json_out::JsonVerdict::fail("trace", "error", err),
        }
        .spec(spec_label)
        .invariant(invariant);
        payload.print();
    }
    result
}

fn run_trace_itf_cmd(
    config: Option<&std::path::Path>,
    spec_override: Option<&std::path::Path>,
    run: &RunArgs,
    itf: &std::path::Path,
    json: bool,
) -> Result<()> {
    if json {
        quint::set_quiet_stdout(true);
    }
    let result = larp::script::run_itf(config, spec_override, run, itf);
    if json {
        let project = run.project(config).ok();
        let invariant = project.as_ref().map(|p| p.manifest.invariant.clone());
        let spec_label = project
            .as_ref()
            .and_then(|p| p.spec(spec_override).ok())
            .map(|s| generate::slash(&s));
        let payload = match &result {
            Ok(()) => {
                let mut v = json_out::JsonVerdict::ok("trace", "written")
                    .field("trace", serde_json::json!(generate::slash(itf)));
                if let Ok(script) = larp::script::path_for(itf) {
                    v = v.field("script", serde_json::json!(generate::slash(&script)));
                }
                v
            }
            Err(err) => json_out::JsonVerdict::fail("trace", "error", err)
                .field("trace", serde_json::json!(generate::slash(itf))),
        }
        .spec(spec_label)
        .invariant(invariant);
        payload.print();
    }
    result
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::Cli;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }
}
