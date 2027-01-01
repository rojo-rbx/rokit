use std::{env::args, path::PathBuf, process::exit, str::FromStr};

use anyhow::{Context, Error, Result, bail};
use tracing::level_filters::LevelFilter;

use rokit::{
    discovery::{discover_non_rokit_tool, discover_tool_spec},
    storage::Home,
    system::{current_exe_name, run_interruptible},
    tool::{ToolAlias, ToolSpec},
};

use crate::util::{find_most_compatible_artifact, init_tracing, prompt_for_trust};

mod info;

use self::info::inform_user_about_potential_fixes;

#[derive(Debug, Clone)]
pub struct Runner {
    exe_name: String,
}

impl Runner {
    pub fn new() -> Self {
        Self {
            exe_name: current_exe_name(),
        }
    }

    pub fn should_run(&self) -> bool {
        self.exe_name != env!("CARGO_BIN_NAME")
    }

    pub async fn run(&self) -> Result<()> {
        // Always log at INFO level when running a managed program
        // unless the user has explicitly set a different level
        // using the RUST_LOG environment variable.
        init_tracing(LevelFilter::INFO);

        let alias = ToolAlias::from_str(&self.exe_name)?;

        let home = Home::load_from_env().await?;
        let spec = discover_tool_spec(&alias, false, false).await;

        let program_args = args().skip(1).collect::<Vec<_>>();
        let program_path = match spec {
            Some(spec) => ensure_tool_installed(&home, &spec).await?,
            // FUTURE: Maybe we should add some kind of "fall-through" setting in
            // Rokit manifests instead of always falling through to non-rokit tools?
            None => match discover_non_rokit_tool(&home, &alias).await {
                Some(path) => path,
                None => bail!(
                    "Failed to find tool '{alias}' in any project manifest file.\
                    \nAdd the tool to a project using 'rokit add' before running it."
                ),
            },
        };

        let code = run_interruptible(&program_path, &program_args)
            .await
            .map_err(Error::from)
            .inspect_err(|e| inform_user_about_potential_fixes(&alias, e))?;

        exit(code);
    }
}

impl Default for Runner {
    fn default() -> Self {
        Self::new()
    }
}

/// Returns the path to the binary for the given tool spec, prompting for trust
/// and installing the tool first if it is not installed yet.
async fn ensure_tool_installed(home: &Home, spec: &ToolSpec) -> Result<PathBuf> {
    let tool_storage = home.tool_storage();
    let tool_cache = home.tool_cache();
    let program_path = tool_storage.tool_path(spec);

    if tokio::fs::metadata(&program_path).await.is_ok() {
        return Ok(program_path);
    }

    // The manifest specifies a tool that is not installed - prompt for trust if
    // necessary, then fetch and install it before running it.
    tracing::info!("Tool {spec} is not installed, installing it now");
    if !tool_cache.is_trusted(spec.id()) {
        if !prompt_for_trust(spec.id().clone()).await? {
            bail!("Tool is not trusted - operation was aborted");
        }
        let _ = tool_cache.add_trust(spec.id().clone());
        home.save().await?;
    }

    let source = home.artifact_source().await?;
    let release_artifact = source
        .get_specific_release(spec)
        .await
        .with_context(|| format!("Failed to fetch release for {spec}"))?;
    let artifact = find_most_compatible_artifact(&release_artifact.artifacts, spec.id())?;
    let contents = source
        .download_artifact_contents(&artifact)
        .await
        .with_context(|| format!("Failed to download contents for {spec}"))?;
    let extracted = artifact
        .extract_contents(contents)
        .await
        .with_context(|| format!("Failed to extract contents for {spec}"))?;
    tool_storage.replace_tool_contents(spec, extracted).await?;
    let _ = tool_cache.add_installed(spec.clone());
    home.save().await?;

    Ok(program_path)
}
