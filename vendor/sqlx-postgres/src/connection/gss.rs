//! Kerberos sign-in through GSSAPI, with the tickets of the operating system's cache.
//!
//! This module is an addition of Tabula to the upstream crate.
//! <https://www.postgresql.org/docs/current/protocol-flow.html#PROTOCOL-FLOW-START-UP>
use crate::connection::stream::PgStream;
use crate::error::Error;
use crate::PgConnectOptions;

#[cfg(not(unix))]
pub(crate) async fn authenticate(_: &mut PgStream, _: &PgConnectOptions) -> Result<(), Error> {
    Err(Error::Configuration(
        "Kerberos sign-in is not available on this platform".into(),
    ))
}

#[cfg(unix)]
pub(crate) async fn authenticate(
    stream: &mut PgStream,
    options: &PgConnectOptions,
) -> Result<(), Error> {
    use cross_krb5::{ClientCtx, InitiateFlags, Step};
    use sqlx_core::rt::spawn_blocking;

    use crate::message::{Authentication, GssResponse};

    /// One exchange is typical. The limit stops a server that never finishes.
    const MAX_STEPS: usize = 10;

    let failed =
        |error| Error::Configuration(format!("Kerberos sign-in failed: {error:#}").into());
    // The library reads the ticket cache and can ask the KDC over the network.
    let target = format!("postgres/{}", options.host);
    let (mut pending, token) = spawn_blocking(move || {
        ClientCtx::new(InitiateFlags::empty(), None, &target, None)
            .map(|(context, token)| (context, token.to_vec()))
    })
    .await
    .map_err(failed)?;
    stream.send(GssResponse(&token)).await?;

    // The context finishes only with a valid answer, so this also proves the server's identity.
    for _ in 0..MAX_STEPS {
        let challenge = match stream.recv_expect::<Authentication>().await? {
            Authentication::GssContinue(token) => token,
            other => {
                return Err(err_protocol!(
                    "expected a GSSAPI token, but received {:?}",
                    other
                ));
            }
        };
        let step = spawn_blocking(move || {
            pending.step(&challenge).map(|step| match step {
                Step::Finished((_, token)) => (None, token.map(|t| t.to_vec())),
                Step::Continue((context, token)) => (Some(context), Some(token.to_vec())),
            })
        })
        .await
        .map_err(failed)?;
        if let Some(token) = &step.1 {
            stream.send(GssResponse(token)).await?;
        }
        match step.0 {
            Some(context) => pending = context,
            None => return Ok(()),
        }
    }
    Err(err_protocol!("the GSSAPI exchange did not finish"))
}
