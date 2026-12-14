//! Where the DeepSeek API key lives.
//!
//! The key goes to the OS keychain (macOS Keychain, Windows Credential
//! Manager, Secret Service) instead of the settings file, which is commonly
//! synced, backed up, or pasted into bug reports.

use gpui::{App, BorrowAppContext as _, Global};

use crate::{SettingsContent, SettingsStore, update_settings_file};

/// The keychain server name. Keep it stable: a new name orphans stored keys.
pub const KEYCHAIN_SERVER: &str = "https://api.deepseek.com";
const KEYCHAIN_ACCOUNT: &str = "deepseek";

/// The key read from the keychain, kept for this session.
#[derive(Default)]
pub struct DeepSeekApiKey(Option<String>);

impl Global for DeepSeekApiKey {}

impl DeepSeekApiKey {
    /// The key stored in the OS keychain, if it was read or saved this session.
    pub fn get(cx: &App) -> Option<String> {
        cx.try_global::<Self>()
            .and_then(|key| key.0.clone())
            .filter(|key| !key.trim().is_empty())
    }

    pub fn set(&mut self, key: Option<String>) {
        self.0 = key.filter(|key| !key.trim().is_empty());
    }
}

/// Reads the key from the OS keychain once, so it survives a restart without
/// living in the settings file.
pub fn load(cx: &mut App) {
    let read = cx.read_credentials(KEYCHAIN_SERVER);
    cx.spawn(async move |cx| {
        let stored = match read.await {
            Ok(stored) => stored,
            Err(error) => {
                log::warn!("Could not read the DeepSeek API key from the OS keychain: {error}");
                return;
            }
        };
        let Some((_, secret)) = stored else {
            return;
        };
        let key = String::from_utf8_lossy(&secret).trim().to_string();
        _ = cx.update_global(|key_store: &mut DeepSeekApiKey, _| key_store.set(Some(key)));
    })
    .detach();
}

/// Keeps the key for this session and writes it to the OS keychain. A failed
/// write puts the key back in the settings file, so it still works after a
/// restart.
pub fn store(key: String, cx: &mut App) {
    remember(&key, cx);
    let write = cx.write_credentials(KEYCHAIN_SERVER, KEYCHAIN_ACCOUNT, key.as_bytes());
    cx.spawn(async move |cx| {
        let Err(error) = write.await else {
            return;
        };
        log::warn!("Could not store the DeepSeek API key in the OS keychain: {error}");
        let _ = cx.update(|cx| {
            let (Some(fs), Some(_)) = (
                <dyn fs::Fs>::try_global(cx),
                cx.try_global::<SettingsStore>(),
            ) else {
                return;
            };
            update_settings_file(fs, cx, move |content, _| {
                content.agent_chat.get_or_insert_default().deepseek_api_key = Some(key);
            });
        });
    })
    .detach();
}

/// Like [`store`], and removes an existing plaintext copy from the settings
/// file once the keychain write succeeds. A failed write keeps the plaintext,
/// so the key still resolves after a restart.
pub fn adopt(key: String, cx: &mut App) {
    remember(&key, cx);
    let write = cx.write_credentials(KEYCHAIN_SERVER, KEYCHAIN_ACCOUNT, key.as_bytes());
    cx.spawn(async move |cx| {
        match write.await {
            Ok(()) => {
                let _ = cx.update(|cx| {
                    let (Some(fs), Some(_)) = (
                        <dyn fs::Fs>::try_global(cx),
                        cx.try_global::<SettingsStore>(),
                    ) else {
                        return;
                    };
                    update_settings_file(fs, cx, |content, _| {
                        if let Some(agent_chat) = content.agent_chat.as_mut() {
                            agent_chat.deepseek_api_key = None;
                        }
                    });
                });
            }
            Err(error) => {
                log::warn!(
                    "Could not move the DeepSeek API key to the OS keychain, it stays in settings: {error}"
                );
            }
        }
    })
    .detach();
}

fn remember(key: &str, cx: &mut App) {
    let key = Some(key.to_owned());
    if cx.try_global::<DeepSeekApiKey>().is_some() {
        cx.update_global(|key_store: &mut DeepSeekApiKey, _| key_store.set(key));
    } else {
        cx.set_global(DeepSeekApiKey(key));
    }
}

/// Takes the plaintext key out of content that is about to be written, so it
/// never reaches the settings file.
pub fn take_from_settings(content: &mut SettingsContent) -> Option<String> {
    take_key(content).filter(|key| !key.trim().is_empty())
}

fn take_key(content: &mut SettingsContent) -> Option<String> {
    content
        .agent_chat
        .as_mut()
        .and_then(|agent_chat| agent_chat.deepseek_api_key.take())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentChatSettingsContent;

    #[gpui::test]
    async fn a_key_stored_on_one_start_comes_back_on_the_next(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(DeepSeekApiKey::default());
            store("sk-restart".to_owned(), cx);
        });
        cx.run_until_parked();

        // A restart keeps the keychain but loses the in-memory copy.
        cx.update(|cx| {
            cx.set_global(DeepSeekApiKey::default());
            load(cx);
        });
        cx.run_until_parked();

        assert_eq!(
            cx.update(|cx| DeepSeekApiKey::get(cx)),
            Some("sk-restart".to_owned())
        );
    }

    #[gpui::test]
    async fn a_keychain_read_at_startup_fills_an_empty_session(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let _ = cx.write_credentials(KEYCHAIN_SERVER, KEYCHAIN_ACCOUNT, b"sk-startup");
        });
        cx.run_until_parked();

        cx.update(crate::init);
        cx.run_until_parked();

        assert_eq!(
            cx.update(|cx| DeepSeekApiKey::get(cx)),
            Some("sk-startup".to_owned())
        );
    }

    fn content_with_key(key: &str) -> SettingsContent {
        SettingsContent {
            agent_chat: Some(AgentChatSettingsContent {
                deepseek_api_key: Some(key.to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn a_plaintext_key_leaves_the_content_that_is_written() {
        let mut content = content_with_key("sk-test");

        assert_eq!(take_from_settings(&mut content), Some("sk-test".to_owned()));
        assert_eq!(
            content
                .agent_chat
                .as_ref()
                .and_then(|agent_chat| agent_chat.deepseek_api_key.as_deref()),
            None
        );
    }

    #[test]
    fn a_blank_key_is_not_moved_anywhere() {
        let mut content = content_with_key("   ");

        assert_eq!(take_from_settings(&mut content), None);
    }
}
