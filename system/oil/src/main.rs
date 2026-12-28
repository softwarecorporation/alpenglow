mod error;
mod install;
mod recipe;
mod signal;
mod system;
#[cfg(feature = "wax")]
mod tap;
#[cfg(test)]
mod test_support;
pub mod util;

use clap::{Parser, Subcommand};
use error::Result;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use system::registry::PackageIndex;

#[derive(Parser)]
#[command(name = "oil")]
#[command(version = env!("CARGO_PKG_VERSION"))]
#[command(about = "Alpenglow native package manager")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    #[arg(short, long, global = true)]
    verbose: bool,

    #[arg(short, long, global = true, help = "Assume yes for all prompts")]
    yes: bool,
}

#[derive(Clone, Debug, PartialEq, Subcommand)]
enum Commands {
    /// Search for packages
    #[command(visible_alias = "s")]
    Search { query: String },
    /// Show package details
    #[command(visible_aliases = ["in", "show"])]
    Info { formula: String },
    /// Install packages
    #[command(visible_aliases = ["i", "add"])]
    Install {
        packages: Vec<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Install a package from a declarative recipe (.yml) file
    #[command(visible_alias = "recipe")]
    InstallRecipe {
        recipe: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    /// Uninstall packages
    #[command(visible_aliases = ["rm", "del"])]
    Uninstall {
        formulae: Vec<String>,
        #[arg(long)]
        all: bool,
    },
    /// Reinstall packages
    #[command(visible_aliases = ["ri", "re"])]
    Reinstall {
        packages: Vec<String>,
        #[arg(long)]
        all: bool,
    },
    /// Upgrade packages
    #[command(visible_alias = "up")]
    Upgrade {
        packages: Vec<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// List packages with available updates
    #[command(visible_aliases = ["od", "out"])]
    Outdated,
    /// Update the package index
    #[command(visible_aliases = ["u", "refresh"])]
    Update,
    /// Staged system installs (rootfs builds)
    System {
        #[command(subcommand)]
        command: SystemCommands,
    },
    #[cfg(feature = "wax")]
    /// Manage third-party package taps
    Tap {
        tap: Option<String>,
        #[command(subcommand)]
        action: Option<TapAction>,
    },
}

#[derive(Clone, Debug, PartialEq, Subcommand)]
enum SystemCommands {
    /// Install packages into a staged rootfs prefix
    Add {
        packages: Vec<String>,
        #[arg(long)]
        prefix: Option<PathBuf>,
        #[arg(long)]
        no_script: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Reinstall packages whose recorded files are missing from the package root
    Sync {
        #[arg(long)]
        prefix: Option<PathBuf>,
    },
    /// Adopt a trusted, reviewed copy of the old ~/.oil/installed.json for this root only
    ImportInventory { file: PathBuf },
}

#[cfg(feature = "wax")]
#[derive(Debug, PartialEq, Clone, Subcommand)]
enum TapAction {
    /// Add a tap
    #[command(visible_alias = "a")]
    Add { tap: String },
    /// Remove a tap
    #[command(visible_aliases = ["rm", "del"])]
    Remove { tap: String },
    /// List configured taps
    #[command(visible_aliases = ["ls", "l"])]
    List,
    /// Update all tap indexes (or one tap)
    #[command(visible_aliases = ["u", "up"])]
    Update { tap: Option<String> },
}

fn main() {
    signal::install_handler();
    let cli = Cli::parse();

    let result: Result<()> = match cli.command {
        Some(cmd) => dispatch_command(cmd),
        None => {
            eprintln!("Usage: oil <command>\nAlpenglow native package manager\nRun `oil --help` for options");
            Ok(())
        }
    };

    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn dispatch_command(cmd: Commands) -> Result<()> {
    match cmd {
        Commands::Search { query } => run_search(query),
        Commands::Info { formula } => run_info(formula),
        Commands::Install { packages, dry_run } => run_install(packages, dry_run),
        Commands::InstallRecipe { recipe, dry_run } => run_install_recipe(recipe, dry_run),
        Commands::Uninstall { formulae, all } => run_uninstall(formulae, all),
        Commands::Reinstall { packages, all } => run_reinstall(packages, all),
        Commands::Upgrade { packages, dry_run } => run_upgrade(packages, dry_run),
        Commands::Outdated => run_outdated(),
        Commands::Update => run_update(),
        Commands::System { command } => run_system(command),
        #[cfg(feature = "wax")]
        Commands::Tap { tap, action } => run_tap(tap, action),
    }
}

#[cfg(feature = "wax")]
fn merge_tap_packages(
    mut all: Vec<system::registry::PackageMetadata>,
) -> Vec<system::registry::PackageMetadata> {
    let taps = match tap::Taps::new() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("warning: failed to load taps: {e}");
            return all;
        }
    };
    let entries: Vec<_> = taps.list().into_iter().cloned().collect();
    std::thread::scope(|s| {
        let handles: Vec<_> = entries
            .iter()
            .map(|entry| {
                s.spawn(|| {
                    let registry = tap::TapRegistry::new(&entry.name, &entry.url);
                    (entry.name.clone(), registry.load())
                })
            })
            .collect();
        for handle in handles {
            let (name, result) = match handle
                .join()
                .map_err(|_| error::OilError::Install("thread panicked while loading tap".into()))
            {
                Ok(res) => res,
                Err(e) => {
                    eprintln!("warning: {e}");
                    continue;
                }
            };
            match result {
                Ok(index) => {
                    eprintln!("Loaded {} packages from tap {}", index.len(), name);
                    all.extend(index);
                }
                Err(e) => eprintln!("warning: failed to load tap {name}: {e}"),
            }
        }
    });
    all
}

#[cfg(feature = "wax")]
fn refresh_tap_packages(
    mut all: Vec<system::registry::PackageMetadata>,
) -> Vec<system::registry::PackageMetadata> {
    let taps = match tap::Taps::new() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("warning: failed to load taps: {e}");
            return all;
        }
    };
    let entries: Vec<_> = taps.list().into_iter().cloned().collect();
    std::thread::scope(|s| {
        let handles: Vec<_> = entries
            .iter()
            .map(|entry| {
                s.spawn(|| {
                    let registry = tap::TapRegistry::new(&entry.name, &entry.url);
                    (entry.name.clone(), registry.update())
                })
            })
            .collect();
        for handle in handles {
            let (name, result) = match handle.join().map_err(|_| {
                error::OilError::Install("thread panicked while refreshing tap".into())
            }) {
                Ok(res) => res,
                Err(e) => {
                    eprintln!("warning: {e}");
                    continue;
                }
            };
            match result {
                Ok(index) => {
                    eprintln!("Refreshed {} packages from tap {}", index.len(), name);
                    all.extend(index);
                }
                Err(e) => eprintln!("warning: failed to refresh tap {name}: {e}"),
            }
        }
    });
    all
}

#[cfg(feature = "wax")]
fn load_registry() -> Result<Vec<system::registry::PackageMetadata>> {
    let apk = system::registry::apk::ApkRegistry::alpine_default().load()?;
    Ok(merge_tap_packages(apk))
}

#[cfg(not(feature = "wax"))]
fn load_registry() -> Result<Vec<system::registry::PackageMetadata>> {
    system::registry::apk::ApkRegistry::alpine_default().load()
}

#[cfg(feature = "wax")]
fn refresh_registry() -> Result<Vec<system::registry::PackageMetadata>> {
    let apk = system::registry::apk::ApkRegistry::alpine_default().refresh()?;
    Ok(refresh_tap_packages(apk))
}

#[cfg(not(feature = "wax"))]
fn refresh_registry() -> Result<Vec<system::registry::PackageMetadata>> {
    system::registry::apk::ApkRegistry::alpine_default().refresh()
}

/// Staged rootfs builds (`oil system add`) keep image packages in /usr/local;
/// runtime installs go to install::PACKAGE_ROOT.
fn install_dest(prefix: Option<&Path>) -> Result<PathBuf> {
    util::security::resolve_install_dest(prefix, Path::new("/usr/local"))
}

fn system_prefix(cli: Option<PathBuf>) -> Option<PathBuf> {
    cli.or_else(|| std::env::var_os("OIL_SYSTEM_PREFIX").map(PathBuf::from))
}

fn run_system_add(packages: Vec<String>, prefix: Option<PathBuf>, dry_run: bool) -> Result<()> {
    if packages.is_empty() {
        return Err(error::OilError::Install(
            "system add requires at least one package".into(),
        ));
    }
    let dest = install_dest(system_prefix(prefix).as_deref())?;
    let registry_packages = load_registry()?;
    let index = PackageIndex::new(&registry_packages);
    if !dry_run {
        util::snapshot::before_transaction("system-add");
    }
    for name in packages {
        let pkg = index
            .find(&name)
            .ok_or_else(|| error::OilError::FormulaNotFound(name.clone()))?;
        if dry_run {
            println!(
                "Would install {} {} into {}",
                pkg.name,
                pkg.version,
                dest.display()
            );
        } else {
            install_package(pkg, &dest)?;
            println!(
                "Installed {} {} into {}",
                pkg.name,
                pkg.version,
                dest.display()
            );
        }
    }
    Ok(())
}

fn run_system(command: SystemCommands) -> Result<()> {
    match command {
        SystemCommands::Add {
            packages,
            prefix,
            no_script: _,
            dry_run,
        } => run_system_add(packages, prefix, dry_run),
        SystemCommands::Sync { prefix } => run_system_sync(prefix),
        SystemCommands::ImportInventory { file } => {
            install::InstallState::import_inventory(&install::package_root()?, &file)?;
            println!("Inventory imported; run oil system sync to verify and reinstall packages");
            Ok(())
        }
    }
}

/// Bring the package root back in line with the install database: any
/// package with a recorded file missing (interrupted transaction, restored
/// or partially wiped /state) is reinstalled from the index.
fn run_system_sync(prefix: Option<PathBuf>) -> Result<()> {
    let root = match system_prefix(prefix) {
        Some(prefix) => {
            util::security::resolve_install_dest(Some(&prefix), Path::new(install::PACKAGE_ROOT))?
        }
        None => install::package_root()?,
    };
    let mut state = install::InstallState::at_locked(&root)?;
    let mut registry: Option<Vec<system::registry::PackageMetadata>> = None;
    let outcome = sync_package_root(&mut state, &root, |name, state| {
        if registry.is_none() {
            registry = Some(load_registry()?);
        }
        let packages = registry.as_deref().unwrap_or_default();
        let index = PackageIndex::new(packages);
        let pkg = select_sync_package(&index, name, state, &root)?;
        let files = install_package(pkg, &root)?;
        Ok((pkg.version.clone(), files))
    });
    if !outcome.repaired.is_empty() {
        state.save()?;
        println!("system sync: reinstalled {}", outcome.repaired.join(", "));
    }
    if !outcome.failed.is_empty() {
        let failed: Vec<String> = outcome
            .failed
            .iter()
            .map(|(name, e)| format!("{name}: {e}"))
            .collect();
        return Err(error::OilError::Install(format!(
            "system sync could not repair {}",
            failed.join("; ")
        )));
    }
    if outcome.repaired.is_empty() {
        println!("system sync: {} is consistent", root.display());
    }
    Ok(())
}

fn select_sync_package<'a>(
    index: &PackageIndex<'a>,
    name: &str,
    state: &install::InstallState,
    root: &Path,
) -> Result<&'a system::registry::PackageMetadata> {
    let recorded = state
        .get(name)
        .ok_or_else(|| error::OilError::FormulaNotFound(name.to_string()))?;
    let pkg = index
        .packages
        .iter()
        .find(|pkg| pkg.name == name && pkg.version == recorded.version)
        .ok_or_else(|| error::OilError::FormulaNotFound(format!("{name}={}", recorded.version)))?;
    let broken = state.broken_packages(root);
    // Resolving `name` could skip this package entirely via a virtual provider.
    let order = index.resolve_install_order(&pkg.depends, |dependency| {
        state
            .get(dependency)
            .filter(|_| dependency != name && !broken.iter().any(|broken| broken == dependency))
            .map(|pkg| pkg.version.as_str())
    })?;
    if !order.is_empty() {
        return Err(error::OilError::Install(format!(
            "{name} has unsatisfied dependencies; install or upgrade them before sync"
        )));
    }
    Ok(pkg)
}

struct SyncOutcome {
    repaired: Vec<String>,
    failed: Vec<(String, error::OilError)>,
}

fn sync_package_root(
    state: &mut install::InstallState,
    root: &Path,
    mut reinstall: impl FnMut(&str, &install::InstallState) -> Result<(String, Vec<PathBuf>)>,
) -> SyncOutcome {
    let broken = state.broken_packages(root);
    if !broken.is_empty() {
        util::snapshot::before_transaction("sync");
    }
    // One unrepairable package (delisted, network, bad signature) must not
    // stop the rest or lose the records of those already reinstalled.
    let mut outcome = SyncOutcome {
        repaired: Vec::new(),
        failed: Vec::new(),
    };
    let mut pending = broken;
    loop {
        let repaired_before = outcome.repaired.len();
        let mut failed = Vec::new();
        for name in pending {
            // Persist intent before extraction: partial writes or a killed process
            // must remain retryable even when every old path is still present.
            state.mark_repair_pending(&name);
            if let Err(error) = state.save() {
                failed.push((name, error));
                continue;
            }
            match reinstall(&name, state) {
                Ok((version, files)) => {
                    state.mark_installed(&name, Some(version.as_str()));
                    state.set_files(&name, root, &files);
                    outcome.repaired.push(name);
                }
                Err(e) => failed.push((name, e)),
            }
        }
        // A repaired runtime can unblock an earlier dependent. Stop when a
        // full pass makes no progress, retaining genuinely unrepairable errors.
        if failed.is_empty() || outcome.repaired.len() == repaired_before {
            outcome.failed = failed;
            break;
        }
        pending = failed.into_iter().map(|(name, _)| name).collect();
    }
    outcome
}

fn run_update() -> Result<()> {
    let registry_packages = refresh_registry()?;
    let index = PackageIndex::new(&registry_packages);
    println!("Updated package index: {} packages", index.packages.len());
    Ok(())
}

fn contains_ignore_ascii_case(haystack: &str, needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    let haystack_bytes = haystack.as_bytes();
    if haystack_bytes.len() < needle.len() {
        return false;
    }

    let first_lower = needle[0].to_ascii_lowercase();
    let first_upper = needle[0].to_ascii_uppercase();
    let needle_tail = &needle[1..];

    let mut pos = 0;
    while pos + needle.len() <= haystack_bytes.len() {
        match memchr::memchr2(
            first_lower,
            first_upper,
            &haystack_bytes[pos..haystack_bytes.len() - needle.len() + 1],
        ) {
            Some(i) => {
                pos += i;
                if haystack_bytes[pos + 1..pos + needle.len()].eq_ignore_ascii_case(needle_tail) {
                    return true;
                }
                pos += 1;
            }
            None => break,
        }
    }
    false
}

fn oil_secure_tmp_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .ok_or_else(|| error::OilError::Install("HOME or USERPROFILE not set".into()))?;
    let tmp_dir = home.join(".oil").join("tmp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&tmp_dir)
            .map_err(|e| {
                error::OilError::Install(format!("failed to create secure tmp dir: {e}"))
            })?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(&tmp_dir).map_err(|e| {
            error::OilError::Install(format!("failed to create secure tmp dir: {e}"))
        })?;
    }
    Ok(tmp_dir)
}

fn run_search(query: String) -> Result<()> {
    let registry_packages = load_registry()?;
    let index = PackageIndex::new(&registry_packages);
    let q = query.to_ascii_lowercase();
    let q_bytes = q.as_bytes();
    let mut results: Vec<_> = index
        .packages
        .iter()
        .filter(|p| {
            contains_ignore_ascii_case(&p.name, q_bytes)
                || contains_ignore_ascii_case(&p.description, q_bytes)
        })
        .collect();
    results.sort_by(|a, b| a.name.cmp(&b.name));
    if results.is_empty() {
        println!("No packages found for '{}'", query);
    } else {
        for pkg in &results {
            println!("{:<20} {}", pkg.name, pkg.version);
        }
    }
    Ok(())
}

fn run_info(formula: String) -> Result<()> {
    let registry_packages = load_registry()?;
    let index = PackageIndex::new(&registry_packages);
    match index.find(&formula) {
        Some(pkg) => {
            println!("Name: {}", pkg.name);
            println!("Version: {}", pkg.version);
            println!("Description: {}", pkg.description);
            println!("URL: {}", pkg.download_url);
            println!("Depends: {}", pkg.depends.join(", "));
        }
        None => return Err(error::OilError::FormulaNotFound(formula)),
    }
    Ok(())
}

fn run_install(packages: Vec<String>, dry_run: bool) -> Result<()> {
    let mut state = if dry_run {
        install::InstallState::new()?
    } else {
        install::InstallState::at_locked(&install::package_root()?)?
    };
    let mut pending = Vec::new();
    let broken = state.broken_packages(&install::package_root()?);

    for name in packages {
        if broken.contains(&name) {
            return Err(error::OilError::Install(format!(
                "{name} needs repair; run oil system sync"
            )));
        }
        if let Some(pkg) = state.get(&name) {
            println!("{} {} already installed", pkg.name, pkg.version);
        } else {
            pending.push(name);
        }
    }

    if pending.is_empty() {
        return Ok(());
    }

    let registry_packages = load_registry()?;
    let index = PackageIndex::new(&registry_packages);
    let order = index.resolve_install_order(&pending, |name| {
        state
            .get(name)
            .filter(|_| !broken.iter().any(|broken| broken == name))
            .map(|pkg| pkg.version.as_str())
    })?;

    let dest = if !dry_run {
        util::snapshot::before_transaction("install");
        Some(install::package_root()?)
    } else {
        None
    };

    for pkg in &order {
        if dry_run {
            println!("Would install {} {}", pkg.name, pkg.version);
        } else {
            let dest = dest.as_ref().ok_or_else(|| {
                error::OilError::Install("Installation destination not set".to_string())
            })?;
            install_recorded(&mut state, pkg, dest)?;
            println!("Installed {} {}", pkg.name, pkg.version);
        }
    }
    Ok(())
}

fn run_install_recipe(recipe_path: PathBuf, dry_run: bool) -> Result<()> {
    let recipe = recipe::Recipe::load(&recipe_path)?;
    let pkg = recipe.to_package_metadata();
    if dry_run {
        println!(
            "Would install {} {} from recipe {}",
            pkg.name,
            pkg.version,
            recipe_path.display()
        );
        return Ok(());
    }
    let (dest, mut state) = recipe_destination(&recipe)?;
    util::snapshot::before_transaction("install");
    install_recorded(&mut state, &pkg, &dest)?;
    println!(
        "Installed {} {} (recipe: {})",
        pkg.name,
        pkg.version,
        recipe_path.display()
    );
    Ok(())
}

fn recipe_destination(recipe: &recipe::Recipe) -> Result<(PathBuf, install::InstallState)> {
    let dest = util::security::resolve_install_dest(None, &recipe.install_dest())?;
    let state = install::InstallState::at_locked(&dest)?;
    Ok((dest, state))
}

fn run_uninstall(formulae: Vec<String>, all: bool) -> Result<()> {
    let mut state = install::InstallState::at_locked(&install::package_root()?)?;
    util::snapshot::before_transaction("uninstall");
    if all {
        state.clear();
    } else {
        for name in &formulae {
            state.remove(name)?;
        }
    }
    state.save()?;
    Ok(())
}

fn run_reinstall(packages: Vec<String>, all: bool) -> Result<()> {
    let mut state = install::InstallState::at_locked(&install::package_root()?)?;
    let names: Vec<String> = if all {
        state.load()?.into_keys().collect()
    } else {
        packages
    };
    let registry_packages = load_registry()?;
    let index = PackageIndex::new(&registry_packages);
    let dest = install::package_root()?;
    util::snapshot::before_transaction("reinstall");
    for name in &names {
        if let Some(_pkg) = state.get(name) {
            if let Some(latest) = index.find(name).filter(|pkg| pkg.name == *name) {
                install_recorded(&mut state, latest, &dest)?;
                println!("Reinstalled {name} {}", latest.version);
            }
        }
    }
    Ok(())
}

fn plan_upgrades<'a>(
    targets: Option<&'a [String]>,
    installed: &'a std::collections::HashMap<String, install::InstalledPackage>,
    index: &'a PackageIndex<'a>,
) -> Vec<(
    &'a String,
    &'a install::InstalledPackage,
    &'a system::registry::PackageMetadata,
)> {
    let mut upgrades = Vec::new();

    if let Some(targets) = targets {
        for name in targets {
            if let Some(current) = installed.get(name) {
                if current.pinned {
                    continue;
                }
                if let Some(latest) = index.find(name) {
                    if latest.name == *name && latest.version != current.version {
                        upgrades.push((name, current, latest));
                    }
                }
            }
        }
    } else {
        for (name, current) in installed {
            if current.pinned {
                continue;
            }
            if let Some(latest) = index.find(name) {
                if latest.name == *name && latest.version != current.version {
                    upgrades.push((name, current, latest));
                }
            }
        }
    }

    upgrades
}

fn run_upgrade(packages: Vec<String>, dry_run: bool) -> Result<()> {
    let mut state = if dry_run {
        install::InstallState::new()?
    } else {
        install::InstallState::at_locked(&install::package_root()?)?
    };
    let installed = state.load()?;
    if installed.is_empty() {
        println!("No packages installed");
        return Ok(());
    }
    let registry_packages = load_registry()?;
    let index = PackageIndex::new(&registry_packages);
    let targets = if packages.is_empty() {
        None
    } else {
        Some(packages)
    };
    let upgrades = plan_upgrades(targets.as_deref(), &installed, &index);

    let dest = if !dry_run && !upgrades.is_empty() {
        util::snapshot::before_transaction("upgrade");
        Some(install::package_root()?)
    } else {
        None
    };

    for (name, current, latest) in &upgrades {
        if dry_run {
            println!(
                "Would upgrade {name}: {} → {}",
                current.version, latest.version
            );
        } else {
            let dest = dest.as_ref().ok_or_else(|| {
                error::OilError::Install("Installation destination not set".to_string())
            })?;
            install_recorded(&mut state, latest, dest)?;
            println!("Upgraded {name}: {} → {}", current.version, latest.version);
        }
    }
    if upgrades.is_empty() {
        println!("All packages are up to date");
    }
    Ok(())
}

fn run_outdated() -> Result<()> {
    let state = install::InstallState::new()?;
    let installed = state.load()?;
    if installed.is_empty() {
        println!("No packages installed");
        return Ok(());
    }
    let registry_packages = load_registry()?;
    let index = PackageIndex::new(&registry_packages);
    let mut outdated = 0;
    for (name, pkg) in &installed {
        if let Some(latest) = index.find(name) {
            if latest.version != pkg.version {
                outdated += 1;
                println!("{} {} -> {}", name, pkg.version, latest.version);
            }
        }
    }
    if outdated == 0 {
        println!("All packages are up to date");
    }
    Ok(())
}

#[cfg(feature = "wax")]
fn handle_tap_add(taps: &mut tap::Taps, name: &str) -> Result<()> {
    let (name, url) = tap::normalize_tap(name)?;
    taps.add(&name, &url);
    taps.save()?;
    println!("Tapped {} ({})", name, url);
    Ok(())
}

#[cfg(feature = "wax")]
fn handle_tap_remove(taps: &mut tap::Taps, name: &str) -> Result<()> {
    taps.remove(name);
    taps.save()?;
    println!("Untapped {}", name);
    Ok(())
}

#[cfg(feature = "wax")]
fn handle_tap_update(taps: &mut tap::Taps, tap: Option<String>) -> Result<()> {
    if let Some(name) = tap {
        let entry = taps.list().into_iter().find(|t| t.name == name);
        if let Some(entry) = entry {
            let registry = tap::TapRegistry::new(&entry.name, &entry.url);
            let index = registry.update()?;
            println!("Updated {} ({} packages)", name, index.len());
        } else {
            return Err(error::OilError::Install(format!("tap not found: {}", name)));
        }
    } else {
        let entries: Vec<_> = taps.list().into_iter().cloned().collect();
        std::thread::scope(|s| {
            let mut handles = Vec::new();
            for entry in entries {
                handles.push(s.spawn(move || {
                    let registry = tap::TapRegistry::new(&entry.name, &entry.url);
                    let result = registry.update();
                    (entry.name, result)
                }));
            }
            for handle in handles {
                let (name, result) = match handle.join().map_err(|_| {
                    error::OilError::Install("thread panicked while updating tap".into())
                }) {
                    Ok(res) => res,
                    Err(e) => {
                        eprintln!("warning: {e}");
                        continue;
                    }
                };
                match result {
                    Ok(index) => println!("Updated {} ({} packages)", name, index.len()),
                    Err(e) => eprintln!("warning: failed to update tap {}: {}", name, e),
                }
            }
        });
    }
    Ok(())
}

#[cfg(feature = "wax")]
fn handle_tap_list(taps: &mut tap::Taps) -> Result<()> {
    let list = taps.list();
    if list.is_empty() {
        println!("No taps configured.");
    } else {
        for t in list {
            println!("{} {}", t.name, t.url);
        }
    }
    Ok(())
}

#[cfg(feature = "wax")]
fn run_tap(tap: Option<String>, action: Option<TapAction>) -> Result<()> {
    let mut taps = tap::Taps::new()?;

    match action {
        Some(TapAction::Add { tap: name }) => handle_tap_add(&mut taps, &name),
        Some(TapAction::Remove { tap: name }) => handle_tap_remove(&mut taps, &name),
        Some(TapAction::Update { tap }) => handle_tap_update(&mut taps, tap),
        Some(TapAction::List) => handle_tap_list(&mut taps),
        None => {
            if let Some(name) = tap {
                handle_tap_add(&mut taps, &name)
            } else {
                handle_tap_list(&mut taps)
            }
        }
    }
}

/// Download, verify and extract one package; returns the files it wrote.
/// `dest` is already validated by the caller (resolve_install_dest or the
/// recipe check), which also lets staged `--prefix` roots through.
fn install_package(pkg: &system::registry::PackageMetadata, dest: &Path) -> Result<Vec<PathBuf>> {
    let tmp = download_package(pkg)?;
    eprintln!("Extracting {}...", pkg.name);
    system::apk_extract::extract_tracked(tmp.path(), dest).map(|(files, _)| files)
}

fn install_recorded(
    state: &mut install::InstallState,
    pkg: &system::registry::PackageMetadata,
    dest: &Path,
) -> Result<()> {
    let tmp = download_package(pkg)?;
    state.record_extraction(&pkg.name, &pkg.version, dest, || {
        eprintln!("Extracting {}...", pkg.name);
        system::apk_extract::extract_tracked(tmp.path(), dest).map(|(files, _)| files)
    })
}

fn download_package(pkg: &system::registry::PackageMetadata) -> Result<tempfile::NamedTempFile> {
    let url = &pkg.download_url;
    eprintln!("Downloading {} {}...", pkg.name, pkg.version);

    let resp = util::security::get_validated(url).map_err(|e| {
        error::OilError::Install(format!("download failed for {}: {e}", pkg.name))
    })?;

    let tmp_dir = oil_secure_tmp_dir()?;
    let mut tmp = tempfile::Builder::new()
        .tempfile_in(&tmp_dir)
        .map_err(|e| error::OilError::Install(format!("temp file: {e}")))?;

    let mut hasher = Sha256::new();
    let mut downloaded = 0usize;
    let mut reader = resp.into_body().into_reader();
    let mut buf = [0u8; 8192];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| error::OilError::Install(format!("read failed for {}: {e}", pkg.name)))?;
        if n == 0 {
            break;
        }
        if downloaded + n > util::security::MAX_DOWNLOAD_BYTES {
            return Err(error::OilError::Install(format!(
                "download for {} exceeds {} bytes",
                pkg.name,
                util::security::MAX_DOWNLOAD_BYTES
            )));
        }
        hasher.update(&buf[..n]);
        tmp.write_all(&buf[..n])
            .map_err(|e| error::OilError::Install(format!("write temp: {e}")))?;
        downloaded += n;
    }

    if let Some(expected) = &pkg.sha256 {
        let actual = hex::encode(hasher.finalize());
        let expected = expected.trim().to_ascii_lowercase();
        if actual != expected {
            return Err(error::OilError::ChecksumMismatch { expected, actual });
        }
    }

    tmp.flush()
        .map_err(|e| error::OilError::Install(format!("flush temp: {e}")))?;

    Ok(tmp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::IsolatedHome;

    /// Restores OIL_SYSTEM_PREFIX even when an assertion panics.
    struct PrefixGuard(Option<std::ffi::OsString>);

    impl Drop for PrefixGuard {
        fn drop(&mut self) {
            match &self.0 {
                Some(v) => std::env::set_var("OIL_SYSTEM_PREFIX", v),
                None => std::env::remove_var("OIL_SYSTEM_PREFIX"),
            }
        }
    }

    #[test]
    fn system_sync_reinstalls_only_packages_with_missing_files() -> Result<()> {
        let _home = IsolatedHome::new();
        let _prefix = PrefixGuard(std::env::var_os("OIL_SYSTEM_PREFIX"));
        // The default root must not be the one sync works on.
        let elsewhere = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OIL_SYSTEM_PREFIX", elsewhere.path());
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("opt/oil");
        std::fs::create_dir_all(root.join("usr/bin"))?;
        std::fs::write(root.join("usr/bin/kept"), "")?;

        let mut state = install::InstallState::at(&root)?;
        for name in ["kept", "lost", "delisted", "zlost"] {
            state.mark_installed(name, Some("1"));
            state.set_files(name, &root, &[root.join("usr/bin").join(name)]);
        }

        let outcome = sync_package_root(&mut state, &root, |name, _state| {
            if name == "delisted" {
                // Simulate an extraction that fills the missing path then fails.
                std::fs::write(root.join("usr/bin/delisted"), "partial")?;
                return Err(error::OilError::FormulaNotFound(name.to_string()));
            }
            let file = root.join("usr/bin").join(name);
            std::fs::write(&file, "")?;
            Ok(("2".to_string(), vec![file]))
        });
        // A failure in the middle does not stop later repairs.
        assert_eq!(outcome.repaired, ["lost", "zlost"]);
        assert_eq!(outcome.failed.len(), 1);
        assert_eq!(outcome.failed[0].0, "delisted");
        assert_eq!(state.get("lost").unwrap().version, "2");
        assert_eq!(state.get("delisted").unwrap().version, "1");
        assert_eq!(state.get("kept").unwrap().version, "1");

        // The database saved is the one under `root`, not the default root.
        state.save()?;
        let reloaded = install::InstallState::at(&root)?;
        assert_eq!(reloaded.get("zlost").unwrap().version, "2");
        assert_eq!(reloaded.broken_packages(&root), ["delisted"]);
        assert!(install::InstallState::new()?.get("zlost").is_none());

        // Only the unrepairable package is still broken.
        let again = sync_package_root(&mut state, &root, |name, _state| {
            Err(error::OilError::FormulaNotFound(name.to_string()))
        });
        assert!(again.repaired.is_empty());
        assert_eq!(again.failed.len(), 1);
        let retried = sync_package_root(&mut state, &root, |name, _state| {
            Ok(("3".into(), vec![root.join("usr/bin").join(name)]))
        });
        assert_eq!(retried.repaired, ["delisted"]);
        assert!(state.broken_packages(&root).is_empty());
        Ok(())
    }

    #[test]
    fn sync_refuses_missing_or_broken_dependencies_before_installing() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut packages = vec![
            system::registry::PackageMetadata {
                name: "app".into(),
                version: "2".into(),
                description: String::new(),
                download_url: "https://example.invalid/app.apk".into(),
                sha256: None,
                installed_size: 0,
                depends: vec!["runtime-api".into()],
                provides: vec![],
            },
            system::registry::PackageMetadata {
                name: "runtime".into(),
                version: "1".into(),
                description: String::new(),
                download_url: "https://example.invalid/runtime.apk".into(),
                sha256: None,
                installed_size: 0,
                depends: vec![],
                provides: vec!["runtime-api".into()],
            },
        ];
        let mut uninstalled_provider = packages[1].clone();
        uninstalled_provider.name = "uninstalled-runtime".into();
        packages.insert(1, uninstalled_provider);
        let mut provider = packages[2].clone();
        provider.name = "app-provider".into();
        provider.provides = vec!["app".into()];
        packages.push(provider);
        let mut state = install::InstallState::at(root.path())?;
        state.mark_installed("app", Some("1"));
        state.mark_installed("app-provider", Some("1"));
        let mut recorded = packages[0].clone();
        recorded.version = "1".into();
        packages[0].depends.clear();
        // Neither a newer app nor the installed provider can substitute for app=1.
        let index = PackageIndex::new(&packages);
        assert!(select_sync_package(&index, "app", &state, root.path()).is_err());
        packages.push(recorded);
        let index = PackageIndex::new(&packages);
        assert!(select_sync_package(&index, "app", &state, root.path()).is_err());
        state.mark_installed("runtime", Some("1"));
        let file = root.path().join("runtime");
        state.set_files("runtime", root.path(), &[file.clone()]);
        assert!(select_sync_package(&index, "app", &state, root.path()).is_err());
        std::fs::write(file, "intact")?;
        assert_eq!(
            select_sync_package(&index, "app", &state, root.path())?.version,
            "1"
        );
        assert_eq!(state.get("app").unwrap().version, "1");
        state.set_files("app", root.path(), &[root.path().join("app")]);
        std::fs::remove_file(root.path().join("runtime"))?;
        let outcome = sync_package_root(&mut state, root.path(), |name, state| {
            let pkg = select_sync_package(&index, name, state, root.path())?;
            let file = root.path().join(name);
            std::fs::write(&file, "repaired")?;
            Ok((pkg.version.clone(), vec![file]))
        });
        assert!(outcome.failed.is_empty());
        assert!(state.broken_packages(root.path()).is_empty());
        assert_eq!(state.get("app").unwrap().version, "1");
        state.save()?;
        assert!(install::InstallState::at(root.path())?.broken_packages(root.path()).is_empty());
        Ok(())
    }

    #[test]
    fn sync_refuses_an_installed_dependency_with_an_unsatisfied_version() -> Result<()> {
        let root = tempfile::tempdir()?;
        let packages = vec![
            system::registry::PackageMetadata {
                name: "app".into(),
                version: "1".into(),
                description: String::new(),
                download_url: String::new(),
                sha256: None,
                installed_size: 0,
                depends: vec!["runtime>=2".into()],
                provides: vec![],
            },
            system::registry::PackageMetadata {
                name: "runtime".into(),
                version: "2".into(),
                description: String::new(),
                download_url: String::new(),
                sha256: None,
                installed_size: 0,
                depends: vec![],
                provides: vec![],
            },
        ];
        let index = PackageIndex::new(&packages);
        let mut state = install::InstallState::at(root.path())?;
        state.mark_installed("app", Some("1"));
        state.mark_installed("runtime", Some("1"));
        let file = root.path().join("runtime");
        std::fs::write(&file, "intact but too old")?;
        state.set_files("runtime", root.path(), &[file]);
        assert!(select_sync_package(&index, "app", &state, root.path()).is_err());
        state.set_files("app", root.path(), &[root.path().join("app")]);
        let outcome = sync_package_root(&mut state, root.path(), |name, state| {
            let pkg = select_sync_package(&index, name, state, root.path())?;
            std::fs::write(root.path().join(name), "must not be extracted")?;
            Ok((pkg.version.clone(), vec![root.path().join(name)]))
        });
        assert_eq!(outcome.failed.len(), 1);
        assert!(outcome.repaired.is_empty());
        assert!(!root.path().join("app").exists());
        assert_eq!(state.get("app").unwrap().version, "1");
        assert!(state.get("app").unwrap().repair_pending);
        for version in ["2", "2.1-r0", "10"] {
            state.mark_installed("runtime", Some(version));
            assert!(select_sync_package(&index, "app", &state, root.path()).is_ok());
        }
        Ok(())
    }

    #[test]
    fn test_contains_ignore_ascii_case() {
        // Happy paths
        assert!(contains_ignore_ascii_case("hello world", b"world"));
        assert!(contains_ignore_ascii_case("HELLO WORLD", b"world"));
        assert!(contains_ignore_ascii_case("hello world", b"WORLD"));
        assert!(contains_ignore_ascii_case("HeLlO wOrLd", b"WoRlD"));

        // Error/not found
        assert!(!contains_ignore_ascii_case("hello world", b"earth"));
        assert!(!contains_ignore_ascii_case("hello", b"hello world"));

        // Edge cases
        assert!(contains_ignore_ascii_case("hello", b"")); // empty needle
        assert!(contains_ignore_ascii_case("", b"")); // empty both
        assert!(!contains_ignore_ascii_case("", b"hello")); // empty haystack
    }

    #[test]
    fn recipe_inventory_belongs_to_its_destination() -> Result<()> {
        let _home = IsolatedHome::new();
        let _prefix = PrefixGuard(std::env::var_os("OIL_SYSTEM_PREFIX"));
        let stage = tempfile::tempdir()?;
        std::env::set_var("OIL_SYSTEM_PREFIX", stage.path());
        let root = install::package_root()?;
        let mut original = install::InstallState::new()?;
        original.mark_installed("pkg", Some("1"));
        original.set_files("pkg", &root, &[root.join("missing")]);
        original.save()?;

        let recipe = recipe::Recipe::parse(
            "name: pkg\nversion: '2'\nsource:\n  url: https://example.invalid/pkg.apk\n",
        )?;
        let (dest, mut state) = recipe_destination(&recipe)?;
        assert_eq!(dest, stage.path().join("usr/local"));
        state.record_extraction(&recipe.name, &recipe.version, &dest, || {
            Ok(vec![dest.join("tool")])
        })?;
        let saved = install::InstallState::at(&dest)?;
        assert_eq!(saved.get("pkg").unwrap().files, ["tool"]);
        assert_eq!(install::InstallState::new()?.get("pkg"), original.get("pkg"));
        Ok(())
    }

    #[test]
    fn test_run_install_recipe_dry_run_does_not_touch_network() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("pkg.yml");
        std::fs::write(
            &path,
            "name: pkg\nversion: \"1.0\"\nsource:\n  url: https://example.invalid/pkg.apk\n",
        )
        .expect("write recipe");

        // dry_run must succeed without ever attempting the download.
        run_install_recipe(path, true).expect("dry run install_recipe should succeed");
    }

    #[test]
    fn test_run_install_recipe_missing_file() {
        let result = run_install_recipe(PathBuf::from("/nonexistent/recipe.yml"), true);
        assert!(result.is_err());
    }

    #[test]
    fn cli_parses_command_aliases() {
        let _home = IsolatedHome::new();
        let cases: Vec<(&[&str], Commands)> = vec![
            (
                &["oil", "s", "vim"],
                Commands::Search {
                    query: "vim".into(),
                },
            ),
            (
                &["oil", "i", "--dry-run", "zlib"],
                Commands::Install {
                    packages: vec!["zlib".into()],
                    dry_run: true,
                },
            ),
            (
                &["oil", "add", "--dry-run", "zlib"],
                Commands::Install {
                    packages: vec!["zlib".into()],
                    dry_run: true,
                },
            ),
            (
                &["oil", "system", "sync"],
                Commands::System {
                    command: SystemCommands::Sync { prefix: None },
                },
            ),
            (
                &["oil", "rm", "pkg"],
                Commands::Uninstall {
                    formulae: vec!["pkg".into()],
                    all: false,
                },
            ),
            (
                &["oil", "del", "pkg"],
                Commands::Uninstall {
                    formulae: vec!["pkg".into()],
                    all: false,
                },
            ),
            (
                &["oil", "ri", "pkg"],
                Commands::Reinstall {
                    packages: vec!["pkg".into()],
                    all: false,
                },
            ),
            (
                &["oil", "up"],
                Commands::Upgrade {
                    packages: vec![],
                    dry_run: false,
                },
            ),
            (&["oil", "u"], Commands::Update),
            (&["oil", "od"], Commands::Outdated),
        ];
        for (argv, want) in cases {
            let cli = Cli::try_parse_from(argv).expect("parse alias argv");
            let cmd = cli.command.expect("subcommand");
            assert_eq!(cmd, want, "argv: {argv:?}");

            // We just want to test CLI parsing aliases.
        }
    }

    #[cfg(feature = "wax")]
    #[test]
    fn cli_parses_tap_action_aliases() {
        let _home = IsolatedHome::new();
        let cli = Cli::try_parse_from(["oil", "tap", "add", "org/tap"]).expect("parse");
        let cmd = cli.command.expect("subcommand");
        assert_eq!(
            cmd,
            Commands::Tap {
                tap: None,
                action: Some(TapAction::Add {
                    tap: "org/tap".to_string()
                }),
            }
        );
    }
}
