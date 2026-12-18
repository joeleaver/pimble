//! What a log line may say of a command, an event or an error
//! (docs/DIAGNOSTICS_CONTRACT.md section 2): warnings are sent as
//! diagnostics, so nothing here carries what a person wrote.

use std::fmt::{Debug, Write};

use pimble_core::{NodeId, StoreId};

use super::{BackendCommand, ThemeCommand};

/// The name of an enum value's variant, from its derived `Debug`: formatting
/// stops at the end of the name, so a command carrying a document's bytes
/// costs no more than a short one.
pub fn variant_name(value: &impl Debug) -> String {
    struct Name(String);
    impl Write for Name {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            for c in s.chars() {
                if !c.is_alphanumeric() && c != '_' {
                    return Err(std::fmt::Error);
                }
                self.0.push(c);
            }
            Ok(())
        }
    }
    let mut name = Name(String::new());
    let _ = write!(name, "{value:?}");
    name.0
}

/// `message` without what it quotes: the sentences people read name notes and
/// what was typed in double quotes. Everything from the first quote to the
/// last goes, since a title may hold quotes of its own.
pub fn unquoted(message: &str) -> String {
    match (message.find('"'), message.rfind('"')) {
        (Some(first), Some(last)) if first < last => format!("{}\"…\"{}", &message[..first], &message[last + 1..]),
        (Some(first), _) => format!("{}\"…", &message[..first]),
        _ => message.to_string(),
    }
}

impl BackendCommand {
    /// The command for a log line: its name, and the store and node it is
    /// about. Never a title, a path, an address, a query or any other value
    /// it carries.
    pub fn described(&self) -> String {
        let mut out = variant_name(self);
        if let BackendCommand::Themes(theme) = self {
            let _ = write!(out, " {}", variant_name(theme));
        }
        let (store, node) = self.about();
        if let Some(store) = store {
            let _ = write!(out, " store {store}");
        }
        if let Some(node) = node {
            let _ = write!(out, " node {node}");
        }
        out
    }

    /// The store and the node a command is about. Every command is named
    /// here, so a new one has to say: ids only, whatever else it carries.
    fn about(&self) -> (Option<StoreId>, Option<NodeId>) {
        use BackendCommand as C;
        match self {
            C::CreateStore { .. }
            | C::OpenStore { .. }
            | C::ListStores
            | C::SyncPersonal { .. }
            | C::NameNodes { .. }
            | C::PluginCall { .. }
            | C::PluginCancel { .. }
            | C::PluginForget { .. }
            | C::Search { .. }
            | C::ListRemoteStores { .. }
            | C::CreateHostedStore { .. }
            | C::ListAgents
            | C::CreateAgent { .. }
            | C::UpdateAgent { .. }
            | C::RemoveAgent { .. }
            | C::ServerInfo
            | C::SendDiagnostics { .. }
            | C::CloudStatus
            | C::CloudSignIn { .. }
            | C::CloudSignOut
            | C::ListNotices
            | C::AcknowledgeNotices { .. }
            | C::AppLinkTaken { .. }
            | C::SetNotifications { .. }
            | C::SetNotificationChannels { .. }
            | C::SetWatchesOn { .. }
            | C::ListWatches
            | C::RegisterPush { .. }
            | C::UnregisterPush { .. }
            | C::SaveAll { .. }
            | C::Stop
            | C::CloudListHostedStores
            | C::CloudListShares
            | C::CloudSetDisplayName { .. } => (None, None),

            C::CloseStore { store_id, .. }
            | C::SaveStore { store_id }
            | C::ListDiscussions { store_id }
            | C::Rejudge { store_id, .. }
            | C::LoadChildren { store_id, .. }
            | C::MoveNodes { store_id, .. }
            | C::ListDeleted { store_id }
            | C::SubscribeStoreChanges { store_id }
            | C::RebuildIndex { store_id }
            | C::AddRemoteStore { remote_store_id: store_id, .. }
            | C::SetStoreSync { store_id, .. }
            | C::GetStoreSync { store_id }
            | C::RemoveReplica { store_id, .. }
            | C::CloudHostStore { store_id }
            | C::CloudAddHostedStore { store_id }
            | C::GetPeople { store_id }
            | C::SubscribePresence { store_id }
            | C::CloudRelayStore { store_id }
            | C::CloudStopRelaying { store_id } => (Some(*store_id), None),

            C::CreateNode { store_id, parent_id: node_id, .. }
            | C::Import { store_id, parent_id: node_id, .. }
            | C::CloudSetShareName { store_id, root: node_id, .. } => (Some(*store_id), *node_id),

            C::MakeFromRecipe { store_id, parent_id: node_id, .. }
            | C::CreateAttachment { store_id, host_id: node_id, .. }
            | C::ListAttachments { store_id, node_id }
            | C::GetNode { store_id, node_id }
            | C::GetChildren { store_id, node_id }
            | C::ApplyUpdate { store_id, node_id, .. }
            | C::RenameNode { store_id, node_id, .. }
            | C::GetMetanode { store_id, node_id }
            | C::SetMetanode { store_id, node_id, .. }
            | C::SetField { store_id, node_id, .. }
            | C::SetNodeAppearance { store_id, node_id, .. }
            | C::DeleteNode { store_id, node_id }
            | C::SplitNode { store_id, node_id, .. }
            | C::JoinBelow { store_id, node_id }
            | C::MoveNode { store_id, node_id, .. }
            | C::UndeleteNode { store_id, node_id }
            | C::TransplantNode { from_store_id: store_id, node_id, .. }
            | C::GetAncestors { store_id, node_id }
            | C::GetThemeChain { store_id, node_id }
            | C::GetProperties { store_id, node_id }
            | C::GetReferences { store_id, node_id }
            | C::CountTextTags { store_id, node_id }
            | C::CreateMount { store_id, parent_id: node_id, .. }
            | C::GetMountState { store_id, node_id, .. }
            | C::BroadcastChanges { store_id, node_id, .. }
            | C::ReconcileNodeContent { store_id, node_id, .. }
            | C::PutBlob { store_id, node_id, .. }
            | C::StorePicture { store_id, node_id, .. }
            | C::MountRemoteStore { target_store_id: store_id, target_parent_id: node_id, .. }
            | C::WatchNode { store_id, node_id, .. }
            | C::UnwatchNode { store_id, node_id }
            | C::PublishPresence { store_id, node_id, .. }
            | C::CloudShareNode { store_id, node_id, .. }
            | C::CloudShareInfo { store_id, node_id }
            | C::CloudShareInvite { store_id, node_id, .. }
            | C::CloudShareRemoveMember { store_id, node_id, .. }
            | C::CloudStopSharing { store_id, node_id } => (Some(*store_id), Some(*node_id)),

            C::ResolveLink { url, .. } => (Some(url.store), Some(url.node)),
            C::GetBlob { url } => (Some(url.store), None),

            C::Themes(theme) => match theme {
                ThemeCommand::List { store_id } => (Some(*store_id), None),
                ThemeCommand::Edit { store_id, node_id, .. } => (Some(*store_id), Some(*node_id)),
                ThemeCommand::New { store_id, apply_to, .. } => (Some(*store_id), *apply_to),
                ThemeCommand::Copy { from_store, from_node, .. } => (Some(*from_store), Some(*from_node)),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{NodeInit, SearchPurpose, TagEdit};
    use pimble_core::Place;

    /// What a person wrote, planted in every command that can carry it.
    const PRIVATE: &str = "Secret Recipe";

    #[test]
    fn a_command_is_described_by_its_name_and_ids_alone() {
        let (store_id, node_id) = (StoreId::new(), NodeId::new());
        let p = || PRIVATE.to_string();
        let init = || NodeInit { node_type: p(), content: PRIVATE.into(), custom: vec![(p(), serde_json::json!(PRIVATE))], request: None };
        let files = pimble_import::Files::from([(p(), PRIVATE.into())]);
        let commands = vec![
            BackendCommand::CreateStore { path: p(), name: p() },
            BackendCommand::OpenStore { path: p() },
            BackendCommand::CreateNode { store_id, parent_id: Some(node_id), title: p(), init: Some(init()), place: Place::Last },
            BackendCommand::CreateAttachment { store_id, host_id: node_id, title: p(), init: init() },
            BackendCommand::ApplyUpdate { store_id, node_id, update: PRIVATE.into() },
            BackendCommand::BroadcastChanges { store_id, node_id, update: PRIVATE.into() },
            BackendCommand::RenameNode { store_id, node_id, title: p() },
            BackendCommand::SetField { store_id, node_id, name: p(), value: Some(p()) },
            BackendCommand::SetNodeAppearance {
                store_id,
                node_id,
                icon: Some(Some(p())),
                color: None,
                background: None,
                tags: Some(TagEdit::Add(p())),
                theme: Some(Some(p())),
            },
            BackendCommand::SplitNode { store_id, node_id, at: vec![], title: Some(p()) },
            BackendCommand::Themes(ThemeCommand::New { store_id, name: p(), base: Some(p()), apply_to: Some(node_id) }),
            BackendCommand::Themes(ThemeCommand::Edit { store_id, node_id, edits: vec![(p(), Some(serde_json::json!(PRIVATE)))] }),
            BackendCommand::Import { store_id, parent_id: Some(node_id), format: pimble_import::Format::Rtf, name: p(), files },
            BackendCommand::CreateMount { store_id, parent_id: node_id, source_store_id: store_id, source_node_id: node_id, title: Some(p()) },
            BackendCommand::StorePicture { store_id, node_id, bytes: PRIVATE.into() },
            BackendCommand::Search { query: p(), stores: vec![store_id], limit: 1, shown: vec![], purpose: SearchPurpose::Panel },
            BackendCommand::ListRemoteStores { url: p(), token: p() },
            BackendCommand::AddRemoteStore { url: p(), remote_store_id: store_id, token: p() },
            BackendCommand::CreateHostedStore { name: p(), kind: p() },
            BackendCommand::CreateAgent { name: p(), grants: vec![] },
            BackendCommand::SendDiagnostics { note: p(), stores: serde_json::json!(PRIVATE) },
            BackendCommand::CloudSignIn { url: p(), email: p(), password: p() },
            BackendCommand::RegisterPush { endpoint: p(), p256dh: p(), auth: p() },
            BackendCommand::CloudSetDisplayName { name: p() },
            BackendCommand::CloudShareNode { store_id, node_id, name: p() },
            BackendCommand::CloudShareInvite { store_id, node_id, email: p(), role: pimble_rpc::MemberRole::Editor },
        ];
        for command in commands {
            let said = command.described();
            assert!(!said.contains("Secret") && !said.contains("Recipe"), "{said}");
            // Nothing but names, "store", "node" and ids: no bytes either.
            let known = [store_id.to_string(), node_id.to_string(), "store".into(), "node".into()];
            for word in said.split(' ').skip(1) {
                let name = word.chars().all(char::is_alphabetic) && word.starts_with(char::is_uppercase);
                assert!(name || known.contains(&word.to_string()), "{word:?} in {said:?}");
            }
        }
        let create = BackendCommand::CreateNode { store_id, parent_id: Some(node_id), title: p(), init: None, place: Place::Last };
        assert_eq!(create.described(), format!("CreateNode store {store_id} node {node_id}"));
        assert_eq!(BackendCommand::Themes(ThemeCommand::List { store_id }).described(), format!("Themes List store {store_id}"));
        assert_eq!(BackendCommand::ListStores.described(), "ListStores");
    }

    #[test]
    fn what_a_sentence_quotes_is_left_out_of_a_log_line() {
        assert_eq!(unquoted("IO error: Access is denied. (os error 5)"), "IO error: Access is denied. (os error 5)");
        assert_eq!(unquoted("The section \"A \"quoted\" title\" cannot be moved."), "The section \"…\" cannot be moved.");
        assert_eq!(unquoted("It ends in \"a title"), "It ends in \"…");
    }
}
