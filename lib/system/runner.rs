use std::ffi::OsStr;
use std::io::Result as IoResult;
use std::process::ExitStatus;
use std::time::Duration;

#[cfg(windows)]
use command_group::AsyncCommandGroup;

use async_signal::{Signal, Signals};
use futures::StreamExt;
use tokio::{
    process::Command,
    time::{Instant, sleep_until},
};

/*
    If we got a signal, we'll return 128 + signal number as our exit code.

    When debugging, and for experienced users, this may
    make it slightly more obvious that the program they were
    running didn't error - it was interrupted by a signal.
*/
const EXIT_CODE_GOT_SIGNAL: i32 = 128;

/*
    How long a command may take to clean up after a signal, before we kill it.
*/
const CLEANUP_GRACE_PERIOD: Duration = Duration::from_secs(5);

fn listen_for_signals() -> IoResult<Signals> {
    if cfg!(target_os = "windows") {
        Signals::new([Signal::Int])
    } else {
        Signals::new([
            Signal::Int,  // Interrupt
            Signal::Term, // Terminate
            Signal::Quit, // Quit
        ])
    }
}

async fn next_signal(signals: &mut Signals) -> Signal {
    loop {
        match signals.next().await {
            Some(Ok(signal)) => return signal,
            Some(Err(err)) => tracing::error!("Failed to listen for signal: {err}"),
            None => std::future::pending().await,
        }
    }
}

/*
    The terminal sends SIGINT and SIGQUIT to every process in the foreground,
    so the command already got those, and sending them again would look like the
    user pressed Ctrl+C twice. SIGTERM is usually sent to only our own process.
*/
#[cfg(unix)]
fn forward_signal(signal: Signal, pid: Option<u32>) {
    use rustix::process::{Pid, Signal as UnixSignal, kill_process};

    if signal == Signal::Term
        && let Some(pid) = pid.and_then(|pid| Pid::from_raw(pid.cast_signed()))
        && let Err(err) = kill_process(pid, UnixSignal::TERM)
    {
        tracing::debug!("Failed to forward signal: {err}");
    }
}

#[cfg(unix)]
fn exit_signal(status: ExitStatus) -> Option<i32> {
    std::os::unix::process::ExitStatusExt::signal(&status)
}

#[cfg(not(unix))]
fn exit_signal(_status: ExitStatus) -> Option<i32> {
    None
}

/**
    Runs the given command with the given arguments and returns its exit code.

    This command is interruptible by passing one of the following signals to Rokit:

    - SIGINT (Ctrl+C)
    - SIGTERM
    - SIGQUIT

    Note that on Windows, only SIGINT (Ctrl+C) is supported, but
    the process may also be reaped as part of the current job group.

    After a signal, the command gets a few seconds to clean up and exit on its own.
    It is killed if it takes longer than that, or as soon as a second signal arrives.

    # Errors

    - If signal listeners could not be created
    - If the given command could not be spawned
*/
pub async fn run_interruptible<C, A, S>(command: C, args: A) -> IoResult<i32>
where
    C: AsRef<OsStr>,
    A: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_with_grace_period(command, args, CLEANUP_GRACE_PERIOD).await
}

async fn run_with_grace_period<C, A, S>(
    command: C,
    args: A,
    grace_period: Duration,
) -> IoResult<i32>
where
    C: AsRef<OsStr>,
    A: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut signals = listen_for_signals()?;

    /*
        Important - we do not want to leave any zombie
        processes behind if this async function is cancelled.

        Note that since we also want to spawn the child process as part
        of the current process group, we have to use the builder API from
        `command-group` to spawn the child process, or this won't work.

        The newer `process-wrap` crate claims to also support this behavior
        for inheriting process group but it doesn't seem to work as expected.
    */
    let mut command = Command::new(command);
    let mut child = {
        #[cfg(unix)]
        {
            command.args(args).kill_on_drop(true).spawn()?
        }
        #[cfg(windows)]
        {
            command.args(args).group().kill_on_drop(true).spawn()?
        }
    };

    // The exit code for the signal we got, and when to stop waiting for cleanup
    let mut interrupted: Option<(i32, Instant)> = None;

    loop {
        let deadline = interrupted.map(|(_, deadline)| deadline);
        let timed_out = async {
            match deadline {
                Some(deadline) => sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };

        tokio::select! {
            // If the spawned process exits, we'll return its exit code. It has none
            // if a signal ended it, then we return a special exit code for that
            // signal. More details above. Interpret any other missing code as 1.
            result = child.wait() => {
                let code = result.ok().and_then(|status| {
                    let signal_code = || exit_signal(status).map(|sig| EXIT_CODE_GOT_SIGNAL + sig);
                    status.code().or_else(signal_code)
                });
                return Ok(code.unwrap_or(1));
            }
            signal = next_signal(&mut signals) => {
                let code = EXIT_CODE_GOT_SIGNAL + (signal as i32);
                if interrupted.is_some() {
                    child.kill().await.ok();
                    return Ok(code);
                }
                #[cfg(unix)]
                forward_signal(signal, child.id());
                interrupted = Some((code, Instant::now() + grace_period));
            }
            () = timed_out => {
                child.kill().await.ok();
                return Ok(interrupted.map_or(EXIT_CODE_GOT_SIGNAL, |(code, _)| code));
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    // The scripts send signals to their parent process, which is this test.
    // Signals reach all listeners in a process, so everything is in one test.
    async fn run(script: &str, grace_period: Duration) -> (i32, Duration) {
        let start = Instant::now();
        let code = run_with_grace_period("sh", ["-c", script], grace_period)
            .await
            .unwrap();
        (code, start.elapsed())
    }

    #[tokio::test]
    async fn signals() {
        let long = Duration::from_secs(20);
        let short = Duration::from_millis(300);

        let (code, _) = run("exit 7", long).await;
        assert_eq!(code, 7, "exit code is passed on");

        let (code, _) = run(
            "trap 'sleep 0.3; exit 7' TERM; kill -TERM $PPID; while :; do sleep 0.05; done",
            long,
        )
        .await;
        assert_eq!(code, 7, "command gets SIGTERM and can finish its cleanup");

        let (code, _) = run(
            "trap 'exit 3' INT; kill -INT $PPID; sleep 0.5; exit 4",
            long,
        )
        .await;
        assert_eq!(code, 4, "SIGINT is not sent a second time");

        let (code, _) = run("kill -TERM $PPID; sleep 30", long).await;
        assert_eq!(code, 143, "command without cleanup exits right away");

        let (code, time) = run("trap '' TERM; kill -TERM $PPID; exec sleep 30", short).await;
        assert_eq!(code, 143, "command that ignores the signal is killed");
        assert!(time >= short && time < long);

        let (code, time) = run(
            "trap '' TERM; kill -TERM $PPID; sleep 0.3; kill -INT $PPID; exec sleep 30",
            long,
        )
        .await;
        assert_eq!(code, 130, "second signal kills the command");
        assert!(time < long);
    }
}
