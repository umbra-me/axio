use crate::store::{Timer, atomic_write};
use std::{fs, io, path::Path};

pub(crate) fn platform() -> Timer {
    #[cfg(target_os = "macos")]
    return Timer::Launchd;
    #[cfg(windows)]
    return Timer::TaskScheduler;
    #[cfg(all(unix, not(target_os = "macos")))]
    return Timer::SystemdUser;
}

pub(crate) fn files(program: &Path, home: &Path) -> io::Result<Vec<(&'static str, String)>> {
    let program = timer_path(program)?;
    let home = timer_path(home)?;
    Ok(match platform() {
        Timer::Launchd => vec![("sh.axio.dispatch.plist", format!(r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>sh.axio.dispatch</string>
  <key>ProgramArguments</key><array><string>{}</string><string>tick</string><string>--home</string><string>{}</string></array>
  <key>StartInterval</key><integer>60</integer>
  <key>RunAtLoad</key><false/>
</dict></plist>
"#, xml(program), xml(home)))],
        Timer::SystemdUser => vec![
            ("axio-dispatch.service", format!("[Service]\nType=oneshot\nExecStart=:{} tick --home {}\n", systemd(program), systemd(home))),
            ("axio-dispatch.timer", "[Timer]\nOnActiveSec=1min\nOnUnitInactiveSec=1min\nUnit=axio-dispatch.service\n\n[Install]\nWantedBy=timers.target\n".into()),
        ],
        Timer::TaskScheduler => vec![("AxioDispatch.xml", format!(r#"<?xml version="1.0" encoding="UTF-8"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers><CalendarTrigger>
    <Repetition><Interval>PT1M</Interval><Duration>P1D</Duration></Repetition>
    <StartBoundary>2020-01-01T00:00:00</StartBoundary>
    <Enabled>true</Enabled>
    <ScheduleByDay><DaysInterval>1</DaysInterval></ScheduleByDay>
  </CalendarTrigger></Triggers>
  <Principals><Principal id="Owner">
    <LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel>
  </Principal></Principals>
  <Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy></Settings>
  <Actions Context="Owner"><Exec>
    <Command>{}</Command><Arguments>{}</Arguments>
  </Exec></Actions>
</Task>
"#, xml(program), xml(&format!("tick --home {}", windows_argument(home)))))],
        Timer::None => unreachable!("platform always has a timer format"),
    })
}

pub(crate) fn stage(dir: &Path, files: &[(&str, String)], install: bool) -> io::Result<()> {
    if !dir.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "staging directory does not exist",
        ));
    }
    let mut absent = Vec::new();
    for (name, expected) in files {
        let path = dir.join(name);
        match fs::symlink_metadata(&path) {
            Ok(meta)
                if meta.is_file()
                    && meta.len() == expected.len() as u64
                    && fs::read(&path)? == expected.as_bytes() => {}
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "staging directory contains a different timer file",
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => absent.push(*name),
            Err(e) => return Err(e),
        }
    }
    for (name, data) in files {
        let path = dir.join(name);
        if install && absent.contains(name) {
            atomic_write(&path, data.as_bytes())?;
        } else if !install && !absent.contains(name) {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

fn timer_path(path: &Path) -> io::Result<&str> {
    path.to_str()
        .filter(|text| path.is_absolute() && !text.chars().any(char::is_control))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "timer requires an absolute Unicode path without control characters",
            )
        })
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn systemd(text: &str) -> String {
    format!(
        "\"{}\"",
        text.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    )
}

fn windows_argument(text: &str) -> String {
    // Quoting a Windows argument doubles runs of backslashes before a quote,
    // including the closing delimiter.
    let mut out = String::from("\"");
    let mut slashes = 0;
    for ch in text.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        let count = if ch == '"' { slashes * 2 + 1 } else { slashes };
        out.extend(std::iter::repeat_n('\\', count));
        out.push(ch);
        slashes = 0;
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}
