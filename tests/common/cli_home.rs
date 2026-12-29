//! Redirect both the user profile and temporary files for a CLI subprocess.
use std::{fs, path::PathBuf, process::Command};

pub struct Home(pub PathBuf);

impl Home {
    pub fn new() -> std::io::Result<Self> {
        let root = std::env::temp_dir().join(format!("ibkr setup {}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        Ok(Self(root))
    }

    pub fn command(&self, executable: &str) -> Command {
        let mut cmd = Command::new(executable);
        cmd.current_dir(&self.0)
            .env_remove("IBKR_CPAPI_LOCAL_CA_FILE");
        for key in ["HOME", "USERPROFILE", "TMPDIR", "TMP", "TEMP"] {
            cmd.env(key, &self.0);
        }
        cmd
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
