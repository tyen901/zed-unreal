use crate::index::LaunchSettings;
use anyhow::{Context, Result};
use jsonc_parser::{ParseOptions, cst::CstRootNode};
use serde::Deserialize;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, Deserialize, clap::ValueEnum, PartialEq, Eq)]
#[value(rename_all = "verbatim")]
pub enum Configuration {
    #[default]
    Development,
    DebugGame,
}

impl Configuration {
    pub fn name(self) -> &'static str {
        match self {
            Self::Development => "Development",
            Self::DebugGame => "DebugGame",
        }
    }
}

#[derive(Clone, Copy)]
pub enum Mode {
    Editor,
    Game,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Options {
    arguments: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Profile {
    pub configuration: Configuration,
    editor: Options,
    game: Options,
}

impl Profile {
    pub fn path(project: &Path) -> PathBuf {
        project.parent().unwrap().join(".zed/unreal.json")
    }

    pub fn load(project: &Path) -> Result<Self> {
        let path = Self::path(project);
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let text =
            fs::read_to_string(&path).with_context(|| format!("Reading {}", path.display()))?;
        let doc = CstRootNode::parse(
            text.trim_start_matches('\u{feff}'),
            &ParseOptions::default(),
        )
        .with_context(|| format!("Invalid JSONC at {}", path.display()))?;
        serde_json::from_value(doc.to_serde_value().unwrap_or_default())
            .with_context(|| format!("Invalid Unreal settings in {}", path.display()))
    }

    pub fn arguments(&self, launch: &LaunchSettings, mode: Mode) -> Vec<String> {
        let mut args = launch.arguments.clone();
        let options = match mode {
            Mode::Editor => &self.editor,
            Mode::Game => {
                args.push("-game".into());
                &self.game
            }
        };
        args.extend_from_slice(&options.arguments);
        args
    }
}
