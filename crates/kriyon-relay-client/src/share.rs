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

/// How a [Shared sign-in] ended, as this computer knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharedSignInEnd {
    Approved,
    /// The person said no, or the device may no longer ask.
    Declined,
    /// This computer isn't signed in to our relay.
    HostSignedOut,
    /// The API said to slow down: the code itself was fine.
    SlowDown,
    /// The API refused the code or couldn't be reached.
    Failed,
}

impl SharedSignInEnd {
    /// What the device hears. It has no word for `SlowDown`; as for `Failed`,
    /// it offers the browser instead.
    #[must_use]
    pub fn answer(self) -> SignInAnswer {
        match self {
            Self::Approved => SignInAnswer::Approved,
            Self::Declined => SignInAnswer::Declined,
            Self::HostSignedOut => SignInAnswer::HostSignedOut,
            Self::SlowDown | Self::Failed => SignInAnswer::Failed,
        }
    }

    /// What the person at this computer reads.
    #[must_use]
    pub fn words(self) -> &'static str {
        match self {
            Self::Approved => "Signed in",
            Self::Declined => "Not signed in",
            Self::HostSignedOut => "Sign this computer in to our relay first",
            Self::SlowDown => "Too many tries. Try again later, or sign in on the device",
            Self::Failed => "Our relay's service didn't accept the code. Try again from the device",
        }
    }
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

    /// The person's answer to the ask they were shown, named by its
    /// `user_code`: yes approves that code with this computer's account.
    /// Only the ask still waiting is answered: a yes to a code that a newer
    /// ask has replaced approves nothing and leaves the newer one waiting
    /// (`None`, as when nothing waits). A yes is declined when the device
    /// may no longer ask (`still_allowed`: a paired Controller) or has
    /// stopped waiting. Returns how it ended.
    pub async fn answer(
        &self,
        relay: &RelayRuntime,
        user_code: &str,
        yes: bool,
        still_allowed: impl FnOnce(&EndpointId) -> bool,
    ) -> Option<SharedSignInEnd> {
        let pending = {
            let mut pending = self.pending.lock().await;
            if pending.as_ref()?.view.user_code != user_code {
                return None;
            }
            pending.take()?
        };
        let approve = yes && !pending.reply.is_closed() && still_allowed(&pending.device);
        let end = if approve {
            relay.approve_for_device(&pending.view.user_code).await
        } else {
            SharedSignInEnd::Declined
        };
        let _ = pending.reply.send(end.answer());
        Some(end)
    }

    /// `device` was removed, made a Viewer or its link closed: its ask goes
    /// unanswered.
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
            line if line.starts_with("GET /api/v1/admin/auth/device?user_code=") => {
                (200, r#"{"status":"pending"}"#.into())
            }
            "POST /api/v1/admin/auth/device/approve" => (200, r#"{"success":true}"#.into()),
            _ => (404, "{}".into()),
        });
        RelayRuntime::new(
            RelaySetup::desktop(Some(&base), Some("https://web.example.test")),
            Box::new(SignedIn(signed_in)),
        )
    }

    #[test]
    fn a_slowed_look_up_is_told_apart_from_a_code_that_was_refused() {
        for (http, end) in [
            (429, SharedSignInEnd::SlowDown),
            (400, SharedSignInEnd::Failed),
        ] {
            let (base, _) = fake_api(move |_, _| (http, "{}".into()));
            let relay = RelayRuntime::new(
                RelaySetup::desktop(Some(&base), Some("https://web.example.test")),
                Box::new(SignedIn(true)),
            );
            run(async {
                assert_eq!(relay.approve_for_device("GOODCODE").await, end);
            });
            assert_eq!(end.answer(), SignInAnswer::Failed, "the device's browser");
        }
        assert!(SharedSignInEnd::SlowDown
            .words()
            .starts_with("Too many tries"));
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
                share.answer(&relay, "ABCD1234", true, |_| true).await,
                Some(SharedSignInEnd::Approved)
            );
            assert_eq!(answered.await, Ok(SignInAnswer::Approved));
            assert_eq!(share.waiting().await, None);
            assert_eq!(
                share.answer(&relay, "ABCD1234", true, |_| true).await,
                None,
                "nothing waits"
            );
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
                share.answer(&relay, "BBBB2222", false, |_| true).await,
                Some(SharedSignInEnd::Declined)
            );
            assert_eq!(second_answered.await, Ok(SignInAnswer::Declined));
        });
    }

    #[test]
    fn a_yes_to_the_code_the_person_saw_never_approves_a_newer_ask() {
        run(async {
            let relay = relay(true);
            let share = SharedSignIn::default();
            let (first, _first_answered) = tokio::sync::oneshot::channel();
            let (second, mut second_answered) = tokio::sync::oneshot::channel();
            share
                .ask(&relay, [1; 32], "Phone".into(), "AAAA1111".into(), first)
                .await;
            // Another device's ask takes its place while the person reads.
            share
                .ask(&relay, [2; 32], "Tablet".into(), "BBBB2222".into(), second)
                .await;
            assert_eq!(
                share.answer(&relay, "AAAA1111", true, |_| true).await,
                None,
                "the code they saw is no longer the one waiting"
            );
            assert!(second_answered.try_recv().is_err(), "nothing approved");
            assert_eq!(
                share.waiting().await.map(|view| view.user_code),
                Some("BBBB2222".into()),
                "the newer ask still waits for its own answer"
            );
        });
    }

    #[test]
    fn a_yes_for_a_device_no_longer_allowed_is_declined() {
        run(async {
            let relay = relay(true);
            let share = SharedSignIn::default();
            let (reply, answered) = tokio::sync::oneshot::channel();
            share
                .ask(&relay, [1; 32], "Phone".into(), "ABCD1234".into(), reply)
                .await;
            // Made a Viewer (or removed) while the ask waited.
            let asked_about = std::sync::Mutex::new(None);
            assert_eq!(
                share
                    .answer(&relay, "ABCD1234", true, |device| {
                        *asked_about.lock().expect("lock") = Some(*device);
                        false
                    })
                    .await,
                Some(SharedSignInEnd::Declined)
            );
            assert_eq!(*asked_about.lock().expect("lock"), Some([1; 32]));
            assert_eq!(answered.await, Ok(SignInAnswer::Declined));
        });
    }

    #[test]
    fn a_yes_after_the_device_stopped_waiting_approves_nothing() {
        run(async {
            let relay = relay(true);
            let share = SharedSignIn::default();
            let (reply, answered) = tokio::sync::oneshot::channel();
            share
                .ask(&relay, [1; 32], "Phone".into(), "ABCD1234".into(), reply)
                .await;
            // Its link closed, or its ten minutes ran out.
            drop(answered);
            assert_eq!(
                share.answer(&relay, "ABCD1234", true, |_| true).await,
                Some(SharedSignInEnd::Declined)
            );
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
