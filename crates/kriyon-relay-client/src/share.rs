//! [Shared sign-in] on the host (ADR-0067): a paired Controller asked to be
//! signed in to our relay with this computer's account. The ask waits here
//! until the person says yes or no; one at a time, a newer one replacing it.

use kriyon_remote::message::{EndpointId, SignInAnswer};
use serde::Serialize;
use tokio::sync::Mutex;

use crate::runtime::RelayRuntime;

/// What the person is asked, as the app shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInAskView {
    /// The paired device's name, as the host knows it.
    pub device_name: String,
    /// The code the device shows: the person checks they match.
    pub user_code: String,
}

/// Where the device hears the answer (the host runtime's `SignInReply`;
/// the phone builds this crate without the host runtime).
pub type SignInReply = tokio::sync::oneshot::Sender<SignInAnswer>;

struct Pending {
    device: EndpointId,
    view: SignInAskView,
    reply: SignInReply,
}

/// The one ask waiting for the person.
#[derive(Default)]
pub struct SharedSignIn {
    pending: Mutex<Option<Pending>>,
}

impl SharedSignIn {
    /// `device` (named `device_name`) asks to be signed in with `user_code`.
    /// A host that isn't signed in answers at once; else the ask waits for
    /// the person, replacing any older one (which is declined). Returns what
    /// to show, or `None` when it was answered already.
    pub async fn ask(
        &self,
        relay: &RelayRuntime,
        device: EndpointId,
        device_name: String,
        user_code: String,
        reply: SignInReply,
    ) -> Option<SignInAskView> {
        if !relay.view().await.signed_in {
            let _ = reply.send(SignInAnswer::HostSignedOut);
            return None;
        }
        let view = SignInAskView {
            device_name,
            user_code,
        };
        let older = self.pending.lock().await.replace(Pending {
            device,
            view: view.clone(),
            reply,
        });
        if let Some(older) = older {
            let _ = older.reply.send(SignInAnswer::Declined);
        }
        Some(view)
    }

    /// The ask waiting now, if any.
    pub async fn waiting(&self) -> Option<SignInAskView> {
        self.pending
            .lock()
            .await
            .as_ref()
            .map(|pending| pending.view.clone())
    }

    /// The person's answer to the ask waiting now: yes approves the code
    /// with this computer's account. Returns how it ended (`None`: nothing
    /// was waiting).
    pub async fn answer(&self, relay: &RelayRuntime, yes: bool) -> Option<SignInAnswer> {
        let pending = self.pending.lock().await.take()?;
        let answer = if yes {
            relay.approve_for_device(&pending.view.user_code).await
        } else {
            SignInAnswer::Declined
        };
        let _ = pending.reply.send(answer);
        Some(answer)
    }

    /// `device` was removed or its link closed: its ask goes unanswered.
    pub async fn forget(&self, device: &EndpointId) {
        let mut pending = self.pending.lock().await;
        if pending.as_ref().is_some_and(|p| p.device == *device) {
            *pending = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::test_api::{fake_api, run};
    use crate::runtime::RelaySetup;
    use kriyon_remote_link::keys::SecretVault;

    /// A keychain item already holding a sign-in.
    struct SignedIn(bool);

    impl SecretVault for SignedIn {
        fn read(&self) -> Result<Option<Vec<u8>>, String> {
            Ok(self
                .0
                .then(|| br#"{"token":"tok","on":true,"pass":null}"#.to_vec()))
        }
        fn write(&self, _secret: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn remove(&self) -> Result<(), String> {
            Ok(())
        }
    }

    fn relay(signed_in: bool) -> RelayRuntime {
        let (base, _) = fake_api(|line, _| match line {
            "POST /api/v1/admin/auth/device/approve" => (200, r#"{"success":true}"#.into()),
            _ => (404, "{}".into()),
        });
        RelayRuntime::new(
            RelaySetup::desktop(Some(&base), Some("https://web.example.test")),
            Box::new(SignedIn(signed_in)),
        )
    }

    #[test]
    fn a_signed_out_host_answers_at_once() {
        run(async {
            let share = SharedSignIn::default();
            let (reply, answered) = tokio::sync::oneshot::channel();
            let shown = share
                .ask(
                    &relay(false),
                    [1; 32],
                    "Phone".into(),
                    "ABCD1234".into(),
                    reply,
                )
                .await;
            assert_eq!(shown, None, "nothing to ask the person");
            assert_eq!(answered.await, Ok(SignInAnswer::HostSignedOut));
        });
    }

    #[test]
    fn the_persons_yes_approves_the_code_and_tells_the_device() {
        run(async {
            let relay = relay(true);
            let share = SharedSignIn::default();
            let (reply, answered) = tokio::sync::oneshot::channel();
            let shown = share
                .ask(&relay, [1; 32], "Phone".into(), "ABCD1234".into(), reply)
                .await
                .expect("asked");
            assert_eq!(shown.user_code, "ABCD1234");
            assert_eq!(share.waiting().await, Some(shown));
            assert_eq!(
                share.answer(&relay, true).await,
                Some(SignInAnswer::Approved)
            );
            assert_eq!(answered.await, Ok(SignInAnswer::Approved));
            assert_eq!(share.waiting().await, None);
            assert_eq!(share.answer(&relay, true).await, None, "nothing waits");
        });
    }

    #[test]
    fn a_newer_ask_replaces_the_older_which_is_declined() {
        run(async {
            let relay = relay(true);
            let share = SharedSignIn::default();
            let (first, first_answered) = tokio::sync::oneshot::channel();
            let (second, second_answered) = tokio::sync::oneshot::channel();
            share
                .ask(&relay, [1; 32], "Phone".into(), "AAAA1111".into(), first)
                .await;
            share
                .ask(&relay, [2; 32], "Tablet".into(), "BBBB2222".into(), second)
                .await;
            assert_eq!(first_answered.await, Ok(SignInAnswer::Declined));
            assert_eq!(
                share.answer(&relay, false).await,
                Some(SignInAnswer::Declined)
            );
            assert_eq!(second_answered.await, Ok(SignInAnswer::Declined));
        });
    }

    #[test]
    fn a_removed_devices_ask_goes() {
        run(async {
            let relay = relay(true);
            let share = SharedSignIn::default();
            let (reply, _answered) = tokio::sync::oneshot::channel();
            share
                .ask(&relay, [1; 32], "Phone".into(), "ABCD1234".into(), reply)
                .await;
            share.forget(&[2; 32]).await;
            assert!(share.waiting().await.is_some(), "another device's stays");
            share.forget(&[1; 32]).await;
            assert_eq!(share.waiting().await, None);
        });
    }
}
