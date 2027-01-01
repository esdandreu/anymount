use super::{
    Attempt, OneDriveConnector, Session, cancel_attempt, classify_basic,
    classify_code, client, install, sign_in_scopes,
};
use crate::domain::{
    AuthorizationAttempt, AuthorizationError, DeviceAuthorization,
    DeviceAuthorizationFlow,
};
use futures::{
    channel::oneshot,
    future::{Either, select},
};
use oauth2::{
    DeviceCodeErrorResponse, DeviceCodeErrorResponseType,
    basic::BasicTokenResponse,
};
use std::time::Duration;

struct DevicePollGuard<'a> {
    session: &'a Session,
    epoch: u64,
    next_interval: Option<Duration>,
}

impl Drop for DevicePollGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.session.state.lock().expect("session state");
        if state.epoch != self.epoch {
            return;
        }
        if let Some(Attempt::Device {
            cancel, interval, ..
        }) = state.attempt.as_mut()
        {
            if let Some(next_interval) = self.next_interval {
                *interval = next_interval;
                *cancel = None;
            } else {
                // The provider may already have consumed the code.
                state.attempt = None;
            }
        }
    }
}

impl OneDriveConnector {
    /// Obtains provider device instructions without synthesizing complete URLs.
    pub async fn begin_device(
        &self,
    ) -> Result<DeviceAuthorization, AuthorizationError> {
        let (oauth, epoch) = {
            let mut state = self.0.state.lock().expect("session state");
            cancel_attempt(&mut state);
            (client(&self.0.binding)?, state.epoch)
        };
        let details = oauth
            .exchange_device_code()
            .add_scopes(sign_in_scopes(self.0.binding.scope))
            .request_async(&self.0.runtime)
            .await;
        let mut state = self.0.state.lock().expect("session state");
        if state.epoch != epoch {
            return Err(AuthorizationError::Cancelled);
        }
        let details: oauth2::StandardDeviceAuthorizationResponse =
            details.map_err(classify_basic)?;
        let expires_at = self
            .0
            .runtime
            .now()
            .saturating_add(details.expires_in().as_secs());
        let instructions = DeviceAuthorization {
            attempt: AuthorizationAttempt::new(epoch),
            verification_uri: details.verification_uri().to_string(),
            user_code: details.user_code().secret().clone(),
            verification_uri_complete: details
                .verification_uri_complete()
                .map(|url| url.secret().clone()),
            expires_at,
        };
        state.attempt = Some(Attempt::Device {
            interval: details.interval(),
            details,
            expires_at,
            cancel: None,
        });
        Ok(instructions)
    }

    async fn poll_device(
        &self,
        attempt: AuthorizationAttempt,
    ) -> Result<(), AuthorizationError> {
        let epoch = attempt.get();
        let (device_code, expires_at, receiver, interval) = {
            let mut state = self.0.state.lock().expect("session state");
            if state.epoch != epoch {
                return Err(AuthorizationError::Cancelled);
            }
            let Some(Attempt::Device {
                details,
                expires_at,
                cancel,
                interval,
            }) = state.attempt.as_mut()
            else {
                return Err(AuthorizationError::InvalidCallback);
            };
            if cancel.is_some() {
                return Err(AuthorizationError::InvalidCallback);
            }
            if *expires_at <= self.0.runtime.now() {
                return Err(AuthorizationError::Expired);
            }
            let (sender, receiver) = oneshot::channel();
            *cancel = Some(sender);
            (
                details.device_code().clone(),
                *expires_at,
                receiver,
                *interval,
            )
        };
        let mut guard = DevicePollGuard {
            session: &self.0,
            epoch,
            next_interval: Some(interval),
        };
        let poll = std::pin::pin!(async {
            let mut interval = interval;
            loop {
                // RFC 8628 requires waiting the provider interval before polling.
                guard.next_interval = Some(interval);
                self.0.runtime.sleep(interval).await;
                if self.0.runtime.now() >= expires_at {
                    return Err(AuthorizationError::Expired);
                }
                guard.next_interval = None;
                let result =
                    self.exchange_device_token(device_code.secret()).await?;
                match result {
                    Ok(grant) => return Ok(grant),
                    Err(error) => match error.error() {
                        DeviceCodeErrorResponseType::AuthorizationPending => {}
                        DeviceCodeErrorResponseType::SlowDown => {
                            interval =
                                interval.saturating_add(Duration::from_secs(5));
                        }
                        DeviceCodeErrorResponseType::AccessDenied => {
                            return Err(AuthorizationError::Declined);
                        }
                        DeviceCodeErrorResponseType::ExpiredToken => {
                            return Err(AuthorizationError::Expired);
                        }
                        DeviceCodeErrorResponseType::Basic(code) => {
                            return Err(classify_code(code));
                        }
                    },
                }
            }
        });
        let result = match select(receiver, poll).await {
            Either::Left(_) => return Err(AuthorizationError::Cancelled),
            Either::Right((result, _)) => result,
        };
        let mut state = self.0.state.lock().expect("session state");
        if state.epoch != epoch {
            return Err(AuthorizationError::Cancelled);
        }
        state.attempt = None;
        install(
            &mut state,
            self.0.binding.scope,
            result?,
            false,
            self.0.runtime.now(),
        )
    }

    async fn exchange_device_token(
        &self,
        device_code: &str,
    ) -> Result<
        Result<BasicTokenResponse, DeviceCodeErrorResponse>,
        AuthorizationError,
    > {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair(
                "grant_type",
                "urn:ietf:params:oauth:grant-type:device_code",
            )
            .append_pair("device_code", device_code)
            .append_pair("client_id", &self.0.binding.client_id)
            .finish();
        let request = oauth2::http::Request::builder()
            .uri(self.0.binding.token_url())
            .method("POST")
            .header("Accept", "application/json")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body.into_bytes())
            .map_err(|_| AuthorizationError::Setup)?;
        let response = self.0.runtime.request(request).await?;
        if response.status() != 200 {
            return serde_json::from_slice(response.body())
                .map(Err)
                .map_err(|_| AuthorizationError::Temporary);
        }
        let json = b"application/json";
        if let Some(value) = response.headers().get("content-type")
            && !value
                .as_bytes()
                .get(..json.len())
                .is_some_and(|media_type| media_type.eq_ignore_ascii_case(json))
        {
            return Err(AuthorizationError::Temporary);
        }
        serde_json::from_slice(response.body())
            .map(Ok)
            .map_err(|_| AuthorizationError::Temporary)
    }
}

#[async_trait::async_trait(?Send)]
impl DeviceAuthorizationFlow for OneDriveConnector {
    async fn begin_device(
        &self,
    ) -> Result<DeviceAuthorization, AuthorizationError> {
        self.begin_device().await
    }
    async fn poll_device(
        &self,
        attempt: AuthorizationAttempt,
    ) -> Result<(), AuthorizationError> {
        self.poll_device(attempt).await
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::AuthorizationError;
    use crate::domain::Authorization;
    use crate::storages::onedrive::{
        OneDriveAccess,
        test_utils::{
            FakeOAuthRuntime, config, connector, snapshot, token, with_runtime,
        },
    };
    use futures::FutureExt;
    use serde_json::json;

    fn device_code(fake: &FakeOAuthRuntime, code: &str) {
        fake.push_json(200, device_details(code));
    }

    fn device_details(code: &str) -> serde_json::Value {
        json!({
            "device_code":code, "user_code":"USER",
            "verification_uri":"https://microsoft.com/devicelogin",
            "expires_in":600, "interval":2
        })
    }

    #[tokio::test]
    async fn selected_device_sign_in_requests_only_the_selected_scope() {
        let fake = FakeOAuthRuntime::new(1_000);
        let mut config = config();
        config.access = OneDriveAccess::Selected {
            drive_id: "drive".into(),
            item_id: "folder".into(),
        };
        let owner = with_runtime(config, "selected".into(), fake.runtime())
            .expect("connector");
        device_code(&fake, "selected-device");

        owner.begin_device().await.expect("begin device sign-in");

        let requests = fake.requests();
        assert_eq!(
            requests[0].url,
            "https://login.microsoftonline.com/organizations/oauth2/v2.0/devicecode"
        );
        assert!(
            url::form_urlencoded::parse(&requests[0].body).any(
                |(name, value)| name == "scope"
                    && value
                        == "Files.SelectedOperations.Selected offline_access"
            )
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_delayed_device_start_cannot_replace_the_latest_attempt() {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let flow = owner.device().expect("device capability");
        let response = fake.defer_response();
        let mut stale = Box::pin(flow.begin_device());
        assert!(stale.as_mut().now_or_never().is_none());
        device_code(&fake, "latest-device");
        let latest = flow.begin_device().await.expect("supersede");
        response
            .send(
                oauth2::http::Response::builder()
                    .status(200)
                    .header("content-type", "application/json")
                    .body(
                        serde_json::to_vec(&device_details("stale-device"))
                            .expect("body"),
                    )
                    .expect("response"),
            )
            .expect("startup still waiting");
        assert_eq!(stale.await.err(), Some(AuthorizationError::Cancelled));
        fake.push_json(200, token("new-access", None));
        flow.poll_device(latest.attempt).await.expect("poll latest");
        assert!(url::form_urlencoded::parse(&fake.requests()[2].body).any(
            |(key, value)| key == "device_code" && value == "latest-device"
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn device_polling_uses_provider_instructions_slowdown_and_typed_outcomes()
     {
        for (error, expected) in [
            ("access_denied", AuthorizationError::Declined),
            ("expired_token", AuthorizationError::Expired),
        ] {
            let fake = FakeOAuthRuntime::new(1000);
            let owner = connector(&fake);
            let flow = owner.device().expect("device capability");
            fake.push_json(200, json!({"device_code":"secret-device", "user_code":"SHOW-USER",
                "verification_uri":"https://microsoft.com/devicelogin", "expires_in":600, "interval":2}));
            let instructions = flow.begin_device().await.expect("device begin");
            assert_eq!(
                instructions.verification_uri,
                "https://microsoft.com/devicelogin"
            );
            assert_eq!(instructions.user_code, "SHOW-USER");
            assert!(instructions.verification_uri_complete.is_none());
            assert!(!format!("{instructions:?}").contains("SHOW-USER"));
            fake.push_json(400, json!({"error":"authorization_pending"}));
            fake.push_json(400, json!({"error":"slow_down"}));
            fake.push_json(
                400,
                json!({"error":error,"error_description":"secret-raw-response"}),
            );
            assert_eq!(
                flow.poll_device(instructions.attempt).await,
                Err(expected)
            );
            assert!(fake.sleeps().ends_with(&[
                std::time::Duration::from_secs(2),
                std::time::Duration::from_secs(7)
            ]));
            assert!(owner.credential_snapshot(0).is_none());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn dropped_device_poll_can_resume_before_an_exchange() {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let flow = owner.device().expect("device capability");
        device_code(&fake, "secret-device");
        let attempt = flow.begin_device().await.expect("begin").attempt;

        let mut poll = Box::pin(flow.poll_device(attempt));
        assert!(poll.as_mut().now_or_never().is_none());
        assert_eq!(
            flow.poll_device(attempt).await,
            Err(AuthorizationError::InvalidCallback)
        );
        drop(poll);
        assert_eq!(fake.requests().len(), 1);

        fake.push_json(200, token("new-access", None));
        flow.poll_device(attempt).await.expect("resume");
        assert_eq!(snapshot(&owner)["access_token"], "new-access");
        let requests = fake.requests();
        assert_eq!(requests.len(), 2);
        assert!(
            url::form_urlencoded::parse(&requests[1].body)
                .any(|(name, value)| name == "device_code"
                    && value == "secret-device")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn dropped_device_poll_preserves_provider_slowdown() {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let flow = owner.device().expect("device capability");
        device_code(&fake, "secret-device");
        let attempt = flow.begin_device().await.expect("begin").attempt;

        fake.push_json(400, json!({"error":"slow_down"}));
        let mut poll = Box::pin(flow.poll_device(attempt));
        assert!(poll.as_mut().now_or_never().is_none());
        assert!(poll.as_mut().now_or_never().is_none());
        assert_eq!(fake.requests().len(), 2);
        drop(poll);

        fake.push_json(200, token("new-access", None));
        flow.poll_device(attempt).await.expect("resume");
        assert_eq!(snapshot(&owner)["access_token"], "new-access");
        assert_eq!(fake.requests()[1].body, fake.requests()[2].body);
        assert!(
            fake.sleeps()
                .ends_with(&[std::time::Duration::from_secs(7); 2])
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn abandoned_exchange_is_not_replayed_or_allowed_to_clear_a_newer_poll()
     {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let flow = owner.device().expect("device capability");
        for supersede in [false, true] {
            device_code(&fake, "secret-device");
            let attempt = flow.begin_device().await.expect("begin").attempt;
            let response = fake.defer_response();
            let mut poll = Box::pin(flow.poll_device(attempt));
            assert!(poll.as_mut().now_or_never().is_none());
            assert!(poll.as_mut().now_or_never().is_none());
            if supersede {
                device_code(&fake, "new-device");
                let latest =
                    flow.begin_device().await.expect("supersede").attempt;
                fake.push_json(200, token("new-access", None));
                let mut newer = Box::pin(flow.poll_device(latest));
                assert!(newer.as_mut().now_or_never().is_none());
                assert_eq!(
                    flow.poll_device(attempt).await,
                    Err(AuthorizationError::Cancelled)
                );
                owner.cancel(attempt);
                drop(poll);
                newer.await.expect("newer poll");
                assert_eq!(snapshot(&owner)["access_token"], "new-access");
            } else {
                drop(poll);
                assert_eq!(
                    flow.poll_device(attempt).await,
                    Err(AuthorizationError::InvalidCallback)
                );
                assert!(owner.credential_snapshot(0).is_none());
                assert_eq!(fake.requests().len(), 2);
            }
            assert!(response.is_canceled());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn device_poll_returns_an_ambiguous_transport_error_without_retrying()
    {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let flow = owner.device().expect("device capability");
        device_code(&fake, "secret-device");
        let attempt = flow.begin_device().await.expect("begin").attempt;
        fake.push_error(AuthorizationError::Temporary);

        assert_eq!(
            flow.poll_device(attempt).await,
            Err(AuthorizationError::Temporary)
        );
        assert_eq!(fake.requests().len(), 2);
        assert!(owner.credential_snapshot(0).is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn device_poll_can_be_cancelled_without_clearing_existing_credentials()
     {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let flow = owner.device().expect("device capability");
        device_code(&fake, "secret-device");
        let attempt = flow.begin_device().await.expect("begin").attempt;
        let response = fake.defer_response();
        let mut poll = Box::pin(flow.poll_device(attempt));
        assert!(poll.as_mut().now_or_never().is_none());
        assert!(poll.as_mut().now_or_never().is_none());
        owner.cancel(attempt);
        assert_eq!(poll.await, Err(AuthorizationError::Cancelled));
        assert!(response.is_canceled());
        assert_eq!(
            flow.poll_device(attempt).await,
            Err(AuthorizationError::Cancelled)
        );
        assert_eq!(
            &*owner
                .request_credentials(None)
                .await
                .expect("existing credentials")
                .token,
            "opaque-old-access"
        );
    }
}
