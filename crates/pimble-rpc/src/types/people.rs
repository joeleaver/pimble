//! Names and the people of a store (docs/PRESENCE_CONTRACT.md section 3).

use pimble_core::{NodeId, StoreId};
use serde::{Deserialize, Serialize};

// ============================================================================
// Names, docs/PRESENCE_CONTRACT.md section 3
// ============================================================================

/// The shares the signed-in account takes part in and the names it goes by
/// in each (`cloudListShares`): what the Shares dialog shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudListSharesResponse {
    /// The default name chosen, `""` for none.
    pub display_name: String,
    /// What the account is called where nothing more particular applies: the
    /// default name, else the local part of the email.
    pub default_name: String,
    pub shares: Vec<CloudShareRow>,
}

/// One share the account takes part in, owned or joined.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudShareRow {
    pub store_id: StoreId,
    /// The shared node; `None` for a whole store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<NodeId>,
    pub name: String,
    pub role: String,
    /// Whether the account owns the store this share is of.
    pub owned: bool,
    /// Whose share it is, by the name they go by in it; `None` for one's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_name: Option<String>,
    /// Shared from its owner's computer (docs/RELAY_CONTRACT.md).
    #[serde(default)]
    pub relayed: bool,
    /// The name chosen for this share, `""` for none.
    pub my_name: String,
    /// What the others in it see.
    pub appears_as: String,
    /// Whether the share is on this device: its store is open here, and (for
    /// a share of somebody else's store) the replica holds its root.
    pub here: bool,
}

/// Set the default name (`cloudSetDisplayName`); empty clears it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudSetDisplayNameRequest {
    pub name: String,
}

/// Set the name the account goes by in one share (`cloudSetShareName`);
/// empty means the default name.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudSetShareNameRequest {
    pub store_id: StoreId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<NodeId>,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudPeopleRequest {
    pub store_id: StoreId,
}

/// Who is who in a store's shares (`cloudPeople`): per scope this device
/// reaches the store through, everyone in it and the name they go by there.
/// How a device turns the account id on a presence frame, a discussion
/// message or a board element into a name. Kept beside the store as derived
/// data (`people.json`), so it answers offline too.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorePeople {
    pub scopes: Vec<ScopePeople>,
    /// Roots of this account's own shares that nobody else holds or is
    /// invited to: known to be empty, where a marked share named in neither
    /// list is one this device has not learned.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alone: Vec<NodeId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopePeople {
    /// The share's node; `None` for the whole store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<NodeId>,
    pub people: Vec<Person>,
    /// What this account goes by in the scope.
    #[serde(default)]
    pub my_name: String,
    /// Whether this account has chosen a name for this scope (the Shares
    /// dialog's "Appear as"); the first open of a share asks when it has not.
    #[serde(default)]
    pub my_name_chosen: bool,
    /// What the share is called (its owner's name for it), or the store's
    /// name for a whole store.
    #[serde(default)]
    pub share_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub user_id: String,
    pub name: String,
    /// Their notice key's public half (docs/NOTIFICATIONS_CONTRACT.md
    /// section 2): what a notice to them is sealed with. `None` until their
    /// account has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice_key: Option<String>,
}

impl StorePeople {
    /// The name `user_id` goes by in the scope rooted at `root` (`None` for
    /// the whole store), else in any scope of the store that names them.
    pub fn name_of(&self, user_id: &str, root: Option<NodeId>) -> Option<&str> {
        fn find<'a>(scope: &'a ScopePeople, user_id: &str) -> Option<&'a str> {
            scope.people.iter().find(|p| p.user_id == user_id).map(|p| p.name.as_str())
        }
        self.scopes
            .iter()
            .find(|scope| scope.root == root)
            .and_then(|scope| find(scope, user_id))
            .or_else(|| self.scopes.iter().find_map(|scope| find(scope, user_id)))
    }

    /// The people who can open a node (docs/NOTIFICATIONS_CONTRACT.md
    /// section 1: whom `@` offers there), from the node's ancestry (`chain`:
    /// the node and its ancestors, nearest first): every scope rooted at one
    /// of them, and the whole store's, each person once, by the name of the
    /// innermost scope that names them.
    pub fn members_of(&self, chain: &[NodeId]) -> Vec<Person> {
        let depth = |root: Option<NodeId>| match root {
            Some(root) => chain.iter().position(|n| *n == root),
            None => Some(chain.len()),
        };
        let mut scopes: Vec<(usize, &ScopePeople)> = self.scopes.iter().filter_map(|s| depth(s.root).map(|d| (d, s))).collect();
        scopes.sort_by_key(|(d, _)| *d);
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for (_, scope) in scopes {
            for person in &scope.people {
                if seen.insert(person.user_id.clone()) {
                    out.push(person.clone());
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod people_tests {
    use super::*;

    fn person(id: &str, name: &str) -> Person {
        Person { user_id: id.into(), name: name.into(), notice_key: None }
    }

    fn scope(root: Option<NodeId>, people: Vec<Person>) -> ScopePeople {
        ScopePeople { root, people, my_name: String::new(), my_name_chosen: true, share_name: String::new() }
    }

    #[test]
    fn the_people_who_can_open_a_note_are_its_shares_members_by_their_innermost_names() {
        let (note, folder, elsewhere) = (NodeId::new(), NodeId::new(), NodeId::new());
        let people = StorePeople {
            scopes: vec![
                scope(None, vec![person("joe", "Joe"), person("ann", "Ann (whole store)")]),
                scope(Some(folder), vec![person("joe", "Joe"), person("will", "Will"), person("ann", "Ann")]),
                scope(Some(elsewhere), vec![person("sam", "Sam")]),
            ],
            ..Default::default()
        };
        let members = people.members_of(&[note, folder]);
        let names: Vec<_> = members.iter().map(|p| (p.user_id.as_str(), p.name.as_str())).collect();
        assert_eq!(names, vec![("joe", "Joe"), ("will", "Will"), ("ann", "Ann")], "the share's names first, the store's after; Sam's share is elsewhere");
        assert_eq!(people.members_of(&[elsewhere]).len(), 3, "the whole store's and Sam's");
        assert!(StorePeople::default().members_of(&[note]).is_empty(), "no shares: nobody");
    }
}
