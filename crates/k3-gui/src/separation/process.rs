use std::{
    io::{self, Read},
    path::Path,
    process::{Child, Command, Output, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use super::{ProgressFile, ProgressPhase, SeparationProgress};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Control {
    Pause,
    Resume,
    Stop,
}

pub(crate) struct Task {
    commands: Sender<Control>,
    worker: JoinHandle<()>,
    stopping: bool,
}

impl Task {
    pub(crate) fn spawn(run: impl FnOnce(Receiver<Control>) + Send + 'static) -> Self {
        let (commands, receiver) = mpsc::channel();
        Self {
            commands,
            worker: thread::spawn(move || run(receiver)),
            stopping: false,
        }
    }

    pub(crate) fn send(&self, command: Control) {
        let _ = self.commands.send(command);
    }

    pub(crate) fn stopping(&self) -> bool {
        self.stopping
    }

    pub(crate) fn stop(&mut self) {
        self.stopping = true;
        self.send(Control::Stop);
    }

    pub(crate) fn shutdown(self) {
        self.send(Control::Stop);
        let _ = self.worker.join();
    }
}

#[cfg(unix)]
struct ProcessTree(rustix::process::Pid);

#[cfg(unix)]
impl ProcessTree {
    fn spawn(command: &mut Command) -> io::Result<(Self, Child)> {
        use std::os::unix::process::CommandExt;
        let child = command.process_group(0).spawn()?;
        Ok((Self(rustix::process::Pid::from_child(&child)), child))
    }

    fn pause(&self, paused: bool) -> io::Result<()> {
        use rustix::process::{Signal, kill_process_group};
        kill_process_group(self.0, if paused { Signal::STOP } else { Signal::CONT })?;
        Ok(())
    }

    fn stop(self) {
        use rustix::process::{Signal, kill_process_group};
        let _ = kill_process_group(self.0, Signal::KILL);
    }
}

#[cfg(windows)]
struct ProcessTree {
    _job: win32job::Job,
    pause_file: std::path::PathBuf,
}

#[cfg(windows)]
impl ProcessTree {
    fn spawn(command: &mut Command) -> io::Result<(Self, Child)> {
        use std::{io::Write, os::windows::io::AsRawHandle, path::PathBuf};
        use win32job::{ExtendedLimitInfo, Job};

        let mut limits = ExtendedLimitInfo::new();
        limits.limit_kill_on_job_close();
        let job = Job::create_with_limit_info(&limits).map_err(io::Error::other)?;
        let pause_file = command
            .get_envs()
            .find_map(|(key, value)| {
                (key == "K3_SEPARATION_PROGRESS_PATH")
                    .then_some(value)
                    .flatten()
            })
            .map(|path| PathBuf::from(path).with_extension("pause"))
            .ok_or_else(|| io::Error::other("Cannot create separation control file"))?;
        // PowerShell waits for stdin before launching any descendants.
        let mut child = command
            .env("K3_WAIT_FOR_JOB", "1")
            .stdin(Stdio::piped())
            .spawn()?;
        let assigned = job
            .assign_process(child.as_raw_handle() as isize)
            .map_err(io::Error::other)
            .and_then(|()| child.stdin.take().unwrap().write_all(b"start\n"));
        if let Err(error) = assigned {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok((
            Self {
                _job: job,
                pause_file,
            },
            child,
        ))
    }

    fn pause(&self, paused: bool) -> io::Result<()> {
        if paused {
            std::fs::write(&self.pause_file, b"")
        } else {
            std::fs::remove_file(&self.pause_file)
        }
    }

    fn stop(self) {
        drop(self);
    }
}

fn drain(mut stream: impl Read + Send + 'static) -> JoinHandle<io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes)?;
        Ok(bytes)
    })
}

pub(super) fn monitor_process(
    mut command: Command,
    project: &Path,
    file: Option<&ProgressFile>,
    commands: &Receiver<Control>,
    mut progress: impl FnMut(SeparationProgress),
) -> Result<Option<Output>, String> {
    let (tree, mut child) =
        ProcessTree::spawn(command.stdout(Stdio::piped()).stderr(Stdio::piped()))
            .map_err(|error| format!("Could not start the separation script: {error}"))?;
    let stdout = drain(child.stdout.take().unwrap());
    let stderr = drain(child.stderr.take().unwrap());
    let mut phase = ProgressPhase::Preparing;
    let mut fraction = None;
    let mut previous = None;
    let mut started = Instant::now();
    let mut paused_since = None;
    let mut pause_requested = false;
    // Keep ownership of the unreaped child while signalling its process group.
    let result = 'monitor: loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(Some(status)),
            Err(error) => break Err(error.to_string()),
            Ok(None) => {}
        }
        if let Some(document) = file.and_then(ProgressFile::read) {
            phase = document.phase;
            fraction = document.fraction;
        }
        #[cfg(unix)]
        let paused = pause_requested;
        #[cfg(windows)]
        let paused = pause_requested && tree.pause_file.with_extension("paused").is_file();
        if paused {
            paused_since.get_or_insert_with(Instant::now);
        } else if let Some(since) = paused_since.take() {
            started += since.elapsed();
        }
        let elapsed = paused_since
            .unwrap_or_else(Instant::now)
            .duration_since(started);
        let current = (phase, fraction, elapsed.as_secs(), pause_requested, paused);
        if previous != Some(current) {
            progress(SeparationProgress {
                phase,
                fraction,
                elapsed,
                pause_requested,
                paused,
            });
            previous = Some(current);
        }
        let control = match commands.recv_timeout(Duration::from_millis(100)) {
            Ok(command) => command,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => Control::Stop,
        };
        if control == Control::Stop {
            // Give a short in-flight project creation or manifest commit time to finish.
            // Killing "k3 new" between mkdir and project.json would block a later retry.
            let writing = || {
                (project.is_dir() && !project.join("project.json").exists())
                    || file
                        .and_then(ProgressFile::read)
                        .is_some_and(|doc| doc.phase == ProgressPhase::SavingProject)
            };
            if writing() {
                if pause_requested {
                    let _ = tree.pause(false);
                }
                let deadline = Instant::now() + Duration::from_secs(3);
                while writing() && Instant::now() < deadline {
                    if let Ok(Some(status)) = child.try_wait() {
                        break 'monitor Ok(Some(status));
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            }
            break Ok(None);
        }
        let pause = control == Control::Pause;
        if pause_requested != pause {
            if let Err(error) = tree.pause(pause) {
                break Err(format!("Could not control separation: {error}"));
            }
            pause_requested = pause;
        }
    };
    if !matches!(result, Ok(Some(_))) {
        tree.stop();
        let _ = child.kill();
        let _ = child.wait();
    }
    let stdout = stdout.join();
    let stderr = stderr.join();
    let Some(status) = result? else {
        return Ok(None);
    };
    let collect = |reader: thread::Result<io::Result<Vec<u8>>>| {
        reader
            .map_err(|_| "Could not collect separation output".to_owned())?
            .map_err(|error| error.to_string())
    };
    Ok(Some(Output {
        status,
        stdout: collect(stdout)?,
        stderr: collect(stderr)?,
    }))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;

    fn ticks(path: &Path) -> u64 {
        fs::metadata(path).map_or(0, |file| file.len())
    }

    fn wait_for_tick(path: &Path, before: u64) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while ticks(path) <= before {
            assert!(Instant::now() < deadline, "worker did not advance");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn start(path: &Path) -> (Task, Receiver<bool>) {
        let mut command = Command::new("bash");
        command.env("TICKS", path).args([
            "-c",
            r#"(for ((i=0; i<250; i++)); do printf . >> "$TICKS"; sleep 0.02; done) & wait"#,
        ]);
        let (sender, events) = mpsc::channel();
        let task = Task::spawn(move |commands| {
            let output = monitor_process(command, Path::new(""), None, &commands, |progress| {
                sender.send(progress.paused).unwrap();
            })
            .unwrap();
            assert!(output.is_none());
        });
        wait_for_tick(path, 0);
        (task, events)
    }

    fn check_paused(task: &Task, events: &Receiver<bool>, path: &Path) {
        task.send(Control::Pause);
        while !events.recv_timeout(Duration::from_secs(2)).unwrap() {}
        thread::sleep(Duration::from_millis(50));
        let before = ticks(path);
        thread::sleep(Duration::from_millis(150));
        assert_eq!(ticks(path), before);
    }

    #[test]
    fn pause_resume_and_stop_control_the_whole_tree() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("ticks");
        let (task, events) = start(&path);
        check_paused(&task, &events, &path);
        let before = ticks(&path);
        task.send(Control::Resume);
        wait_for_tick(&path, before);
        task.send(Control::Stop);
        task.worker.join().unwrap();
        let stopped = ticks(&path);
        thread::sleep(Duration::from_millis(100));
        assert_eq!(ticks(&path), stopped);
    }

    #[test]
    fn shutdown_reaps_paused_and_running_jobs_independently() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        let (paused, events) = start(&first);
        let (running, _events) = start(&second);
        check_paused(&paused, &events, &first);
        let start = Instant::now();
        paused.shutdown();
        wait_for_tick(&second, ticks(&second));
        running.shutdown();
        assert!(start.elapsed() < Duration::from_secs(3));
        let stopped = ticks(&second);
        thread::sleep(Duration::from_millis(100));
        assert_eq!(ticks(&second), stopped);
    }
}
