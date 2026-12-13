use std::{
    future::Future,
    io::{self, Write},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use anymount::config_repositories::ConfigDir;
use anymount::drivers::native_signal::NativeSignal;
use anymount::{
    ConfigRepository, SaveCredentialsError,
    domain::{DeviceAuthorization, RecordCredentialUpdate},
};
use color_eyre::eyre::eyre;

use super::diagnostic;

/// Authorizes an existing named storage configuration.
#[derive(clap::Args, Debug, Clone)]
pub struct AuthCommand {
    /// Configuration name, without its file extension.
    pub name: String,
}

impl AuthCommand {
    pub async fn execute(
        &self,
        config_dir: Option<PathBuf>,
    ) -> color_eyre::Result<()> {
        let mut signals = NativeSignal::new()?;
        let interrupt = signals.recv();
        tokio::pin!(interrupt);
        let repository =
            config_dir.map_or_else(ConfigDir::default, ConfigDir::new);
        let record = repository.find(&self.name)?;
        let authorization =
            record.connector()?.authorization().ok_or_else(|| {
                eyre!("this storage does not support OAuth authorization")
            })?;
        let flow = authorization.device().ok_or_else(|| {
            eyre!("this storage does not support device-code authorization required by the native CLI")
        })?;
        let record_id = record
            .record_id()
            .ok_or_else(|| eyre!("no repository record for '{}'", self.name))?;
        let device = tokio::select! {
            biased;
            result = &mut interrupt => {
                result?;
                return Err(eyre!("authorization cancelled"));
            }
            result = flow.begin_device() => result?,
        };
        if let Err(error) =
            write_instructions(&mut io::stderr().lock(), &device)
        {
            authorization.cancel(device.attempt);
            return Err(error.into());
        }
        tokio::select! {
            biased;
            result = &mut interrupt => {
                authorization.cancel(device.attempt);
                result?;
                return Err(eyre!("authorization cancelled"));
            }
            result = flow.poll_device(device.attempt) => result?,
        }
        save_credentials(
            |after| {
                let repository = &repository;
                async move {
                    let Some(update) = authorization.credential_snapshot(after)
                    else {
                        return Ok(None);
                    };
                    repository
                        .save_credentials(RecordCredentialUpdate {
                            record: Arc::clone(record_id),
                            update,
                        })
                        .await
                }
            },
            &mut interrupt,
        )
        .await?;
        diagnostic(format_args!("Credentials saved for '{}'.", self.name));
        Ok(())
    }
}

async fn save_credentials<F>(
    mut save: impl FnMut(u64) -> F,
    mut interrupt: impl Future<Output = io::Result<()>> + Unpin,
) -> color_eyre::Result<()>
where
    F: Future<Output = Result<Option<u64>, SaveCredentialsError>>,
{
    let mut saved = 0;
    loop {
        match save(saved).await {
            Ok(Some(generation)) => saved = generation,
            Ok(None) => return Ok(()),
            Err(_) => {
                diagnostic(format_args!(
                    "Sign-in succeeded but saving failed; retrying the retained credentials. Ctrl-C to stop."
                ));
                tokio::select! {
                    biased;
                    result = &mut interrupt => {
                        result?;
                        return Err(eyre!("credentials remain unsaved"));
                    }
                    () = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
            }
        }
    }
}

fn write_instructions(
    output: &mut impl Write,
    device: &DeviceAuthorization,
) -> std::io::Result<()> {
    writeln!(
        output,
        "Open {} and enter code {}.",
        device.verification_uri, device.user_code
    )?;
    if let Some(complete) = &device.verification_uri_complete {
        writeln!(output, "Or open {complete}")?;
    }
    writeln!(
        output,
        "Expires at Unix time {}. Waiting for sign-in...",
        device.expires_at
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use anymount::domain::AuthorizationAttempt;

    #[tokio::test]
    async fn interrupt_during_failed_save_waits_for_the_write() {
        use std::{
            cell::Cell,
            future::poll_fn,
            pin::pin,
            task::{Context, Poll, Waker},
        };

        let attempts = Cell::new(0);
        let save_finished = Cell::new(false);
        let signalled = Cell::new(false);
        let save = |_| {
            attempts.set(attempts.get() + 1);
            poll_fn(|_| {
                if save_finished.get() {
                    Poll::Ready(Err(SaveCredentialsError))
                } else {
                    Poll::Pending
                }
            })
        };
        let mut interrupt = pin!(poll_fn(|_| {
            if signalled.get() {
                Poll::Ready(Ok(()))
            } else {
                Poll::Pending
            }
        }));
        let mut operation = pin!(save_credentials(save, &mut interrupt));
        let mut context = Context::from_waker(Waker::noop());
        assert!(operation.as_mut().poll(&mut context).is_pending());
        signalled.set(true);
        assert!(operation.as_mut().poll(&mut context).is_pending());
        save_finished.set(true);
        let Poll::Ready(result) = operation.as_mut().poll(&mut context) else {
            panic!("pending interrupt should stop retries");
        };
        assert_eq!(
            result
                .expect_err("the credentials could not be saved")
                .to_string(),
            "credentials remain unsaved"
        );
        assert_eq!(attempts.get(), 1);
    }

    #[test]
    fn displays_device_instructions_without_synthesizing_a_complete_url() {
        let device = DeviceAuthorization {
            attempt: AuthorizationAttempt::new(1),
            verification_uri: "https://login.example/device".to_owned(),
            user_code: "ABCD-EFGH".to_owned(),
            verification_uri_complete: None,
            expires_at: 2000000000,
        };
        let mut output = Vec::new();
        write_instructions(&mut output, &device).expect("write instructions");
        let text = String::from_utf8(output).expect("utf8");
        assert!(text.contains("https://login.example/device"));
        assert!(text.contains("ABCD-EFGH"));
        assert!(text.contains("2000000000"));
        assert!(!text.contains("user_code="));
        assert!(!text.contains("Or open"));
    }

    #[test]
    fn displays_only_provider_supplied_complete_url() {
        let device = DeviceAuthorization {
            attempt: AuthorizationAttempt::new(1),
            verification_uri: "https://login.example/device".to_owned(),
            user_code: "ABCD-EFGH".to_owned(),
            verification_uri_complete: Some(
                "https://login.example/device?provided=complete".to_owned(),
            ),
            expires_at: 2000000000,
        };
        let mut output = Vec::new();
        write_instructions(&mut output, &device).expect("write instructions");
        let text = String::from_utf8(output).expect("utf8");
        assert!(text.contains(
            "Or open https://login.example/device?provided=complete"
        ));
    }
}
