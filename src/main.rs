//! CLI `sigma-btrfs` — subvolume + snapshot manager.

use clap::{Parser, Subcommand};
use sigmaos_btrfs_subvols::SubvolStore;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "sigma-btrfs", about = "SigmaOS btrfs subvolume manager")]
struct Cli {
    #[arg(long, global = true)]
    db: Option<PathBuf>,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Create a subvolume.
    Create {
        path: String,
        #[arg(long)]
        quota: Option<u64>,
    },
    /// Delete an empty subvolume.
    Delete { path: String },
    /// Snapshot a subvolume.
    Snap {
        path: String,
        snap_path: String,
        #[arg(long)]
        rw: bool,
    },
    /// Delete a snapshot by id.
    Unsnap { id: u64 },
    /// List snapshots of a subvolume.
    Snaps { path: String },
    /// List all subvolumes.
    List,
    /// Set used bytes (quota-checked).
    SetUsed { path: String, used: u64 },
    /// Set quota.
    SetQuota { path: String, quota: Option<u64> },
}

fn db_path(cli: &Option<PathBuf>) -> PathBuf {
    cli.clone()
        .or_else(SubvolStore::default_path)
        .unwrap_or_else(|| PathBuf::from("btrfs-subvols.json"))
}

fn load(cli: &Option<PathBuf>) -> Result<SubvolStore, Box<dyn std::error::Error>> {
    Ok(SubvolStore::load(&db_path(cli))?)
}

fn save(cli: &Option<PathBuf>, s: &SubvolStore) -> Result<(), Box<dyn std::error::Error>> {
    Ok(s.save(&db_path(cli))?)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::init();
    let cli = Cli::parse();
    match cli.command {
        Commands::Create { path, quota } => {
            let mut s = load(&cli.db)?;
            s.create(&path, quota)?;
            save(&cli.db, &s)?;
            println!("created {}", path);
        }
        Commands::Delete { path } => {
            let mut s = load(&cli.db)?;
            s.delete(&path)?;
            save(&cli.db, &s)?;
            println!("deleted {}", path);
        }
        Commands::Snap {
            path,
            snap_path,
            rw,
        } => {
            let mut s = load(&cli.db)?;
            let id = s.snap(&path, &snap_path, !rw, now())?;
            save(&cli.db, &s)?;
            println!("snapshot #{} at {}", id, snap_path);
        }
        Commands::Unsnap { id } => {
            let mut s = load(&cli.db)?;
            s.unsnap(id)?;
            save(&cli.db, &s)?;
            println!("deleted snapshot #{}", id);
        }
        Commands::Snaps { path } => {
            for sn in load(&cli.db)?.snaps_of(&path) {
                println!("#{} {} -> {} used={}", sn.id, sn.path, sn.source, sn.used);
            }
        }
        Commands::List => {
            for sv in load(&cli.db)?.list() {
                println!(
                    "{:<20} used={} quota={:?} snaps={}",
                    sv.path,
                    sv.used,
                    sv.quota
                        .map(|q| q.to_string())
                        .unwrap_or_else(|| "unlimited".into()),
                    sv.snapshots.len()
                );
            }
        }
        Commands::SetUsed { path, used } => {
            let mut s = load(&cli.db)?;
            s.set_used(&path, used)?;
            save(&cli.db, &s)?;
            println!("{} used={}", path, used);
        }
        Commands::SetQuota { path, quota } => {
            let mut s = load(&cli.db)?;
            s.set_quota(&path, quota)?;
            save(&cli.db, &s)?;
            println!("{} quota={:?}", path, quota);
        }
    }
    Ok(())
}
