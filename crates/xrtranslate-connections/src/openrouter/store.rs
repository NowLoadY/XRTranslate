use super::*;
use crate::{
    AccountProvider, AccountSnapshot,
    accounts::{Accounts, SavedAccount},
};

pub(super) type State = Accounts<Credentials>;
pub(super) type Profile = SavedAccount<Credentials>;

// Deliberately no Debug: only AccountSnapshot can cross the presentation boundary.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Credentials {
    pub api_key: String,
}

impl State {
    pub fn load(store: &AccountStore) -> Result<Self> {
        let state = Self::read(store, AccountProvider::Openrouter).map_err(|_| Error::Storage)?;
        if state
            .profiles
            .iter()
            .any(|p| p.id.is_empty() || p.subject.is_empty())
        {
            return Err(Error::Storage);
        }
        Ok(state)
    }

    pub fn save(&self, store: &AccountStore) -> Result<()> {
        self.write(store, AccountProvider::Openrouter)
            .map_err(|_| Error::Storage)
    }
}

pub fn snapshot(store: &AccountStore) -> Result<AccountSnapshot> {
    Ok(State::load(store)?.snapshot(AccountProvider::Openrouter, true))
}

pub fn select_profile(store: &AccountStore, id: &str) -> Result<()> {
    let _lock = store
        .lock(AccountProvider::Openrouter)
        .map_err(|_| Error::Storage)?;
    let mut state = State::load(store)?;
    state.select(id).map_err(|_| Error::Storage)?;
    state.save(store)
}

pub(super) async fn lock(store: &AccountStore) -> Result<std::fs::File> {
    let store = store.clone();
    tokio::task::spawn_blocking(move || store.lock(AccountProvider::Openrouter))
        .await
        .map_err(|_| Error::Storage)?
        .map_err(|_| Error::Storage)
}

pub(super) fn expire(state: &mut State) {
    if let Some(id) = state.active.clone() {
        state.disconnect(&id, true);
    }
}
