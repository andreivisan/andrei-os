//! Runtime configuration, from environment variables (a `.env` file is not
//! loaded automatically; use your shell or the launchd plist).

use std::path::PathBuf;

use chrono_tz::Tz;

#[derive(Debug, Clone)]
pub struct Config {
    /// Root for everything the app owns: DB, Markdown content, media, posters.
    pub data_dir: PathBuf,
    /// Address to listen on. None = the first free port from `DEFAULT_PORT` up.
    pub bind: Option<String>,
    pub tz: Tz,
    /// Name of the top-level Apple Notes folder that holds the second brain.
    pub notes_root_folder: String,
    pub notes_db: PathBuf,
    pub notes_container: PathBuf,
    pub reminders_stores: PathBuf,
    pub calendar_db: PathBuf,
    /// Calendars to import (ANDREIOS_CALENDARS="Business,Life"); empty = every
    /// titled calendar except the system ones in `apple::calendar::EXCLUDED`.
    pub calendars: Vec<String>,
    pub tmdb_api_key: Option<String>,
    /// Background sync interval for `serve`; 0 disables it.
    pub sync_interval_mins: u64,
    pub whisper_model: PathBuf,
    pub ffmpeg_bin: PathBuf,
    /// Local model servers besides the well-known ones (`assistant::provider`).
    pub llm_urls: Vec<String>,
    /// Context window asked of Ollama, in tokens.
    pub llm_context: u32,
    /// Sound and banner when the focus timer rings (ANDREIOS_NOTIFY=0: neither).
    pub notify: bool,
}

/// The background (launchd) copy normally has this one; a copy started by hand
/// next to it moves on to the following port.
pub const DEFAULT_PORT: u16 = 4000;

fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

fn env_list(key: &str) -> Vec<String> {
    env(key)
        .map(|s| {
            s.split(',')
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let home = home();
        let data_dir = env("ANDREIOS_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("Library/Application Support/AndreiOS"));
        let tz: Tz = env("ANDREIOS_TZ")
            .unwrap_or_else(|| "Europe/Bucharest".into())
            .parse()
            .map_err(|e| anyhow::anyhow!("ANDREIOS_TZ: {e}"))?;
        let notes_container = home.join("Library/Group Containers/group.com.apple.notes");
        Ok(Self {
            bind: env("ANDREIOS_BIND"),
            tz,
            notes_root_folder: env("ANDREIOS_NOTES_ROOT").unwrap_or_else(|| "AndreiOS".into()),
            notes_db: notes_container.join("NoteStore.sqlite"),
            notes_container,
            reminders_stores: home
                .join("Library/Group Containers/group.com.apple.reminders/Container_v1/Stores"),
            calendar_db: home
                .join("Library/Group Containers/group.com.apple.calendar/Calendar.sqlitedb"),
            calendars: env_list("ANDREIOS_CALENDARS"),
            tmdb_api_key: env("TMDB_API_KEY"),
            sync_interval_mins: env("ANDREIOS_SYNC_INTERVAL_MINS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(15),
            whisper_model: env("ANDREIOS_WHISPER_MODEL")
                .map(PathBuf::from)
                .unwrap_or_else(|| data_dir.join("models/ggml-large-v3-turbo.bin")),
            ffmpeg_bin: env("ANDREIOS_FFMPEG_BIN")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/opt/homebrew/bin/ffmpeg")),
            llm_urls: env_list("ANDREIOS_LLM_URLS"),
            llm_context: env("ANDREIOS_LLM_CONTEXT")
                .and_then(|v| v.parse().ok())
                .unwrap_or(32_768),
            notify: env("ANDREIOS_NOTIFY").as_deref() != Some("0"),
            data_dir,
        })
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("andrei-os.db")
    }
    /// The assistant's conversations, apart from the second brain itself.
    pub fn chat_db_path(&self) -> PathBuf {
        self.data_dir.join("chat.db")
    }
    pub fn app_notes_dir(&self) -> PathBuf {
        self.data_dir.join("app-notes")
    }
    pub fn content_dir(&self) -> PathBuf {
        self.data_dir.join("content")
    }
    pub fn media_dir(&self) -> PathBuf {
        self.data_dir.join("media")
    }
    pub fn posters_dir(&self) -> PathBuf {
        self.data_dir.join("posters")
    }

    /// What was put on cards.
    pub fn files_dir(&self) -> PathBuf {
        self.data_dir.join("files")
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        for d in [
            self.data_dir.clone(),
            self.content_dir(),
            self.app_notes_dir(),
            self.media_dir(),
            self.posters_dir(),
            self.files_dir(),
        ] {
            std::fs::create_dir_all(d)?;
        }
        Ok(())
    }
}
