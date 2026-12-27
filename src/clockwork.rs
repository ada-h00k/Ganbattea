//! Platform-neutral timing and alarm logic used by the Qt adapter.

use chrono::{DateTime, Duration as ChronoDuration, Local, NaiveDate, Timelike};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_TIMER_SECONDS: u64 = 7 * 24 * 60 * 60;

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimerEntry {
    pub id: u64,
    pub label: String,
    pub total_seconds: u64,
    #[serde(default)]
    remaining_ms: i64,
    #[serde(default)]
    ends_at_ms: Option<i64>,
}

impl TimerEntry {
    fn new(id: u64, label: String, total_seconds: u64) -> Self {
        let total_seconds = total_seconds.clamp(1, MAX_TIMER_SECONDS);
        Self {
            id,
            label,
            total_seconds,
            remaining_ms: (total_seconds as i64).saturating_mul(1000),
            ends_at_ms: None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.ends_at_ms.is_some()
    }

    pub fn ends_at_ms(&self) -> Option<i64> {
        self.ends_at_ms
    }

    pub fn remaining_ms(&self) -> i64 {
        match self.ends_at_ms {
            Some(ends_at) => ends_at.saturating_sub(now_unix_ms()).max(0),
            None => self.remaining_ms.max(0),
        }
    }

    pub fn display(&self) -> String {
        format_hms(Duration::from_millis(self.remaining_ms().max(0) as u64))
    }

    /// Returns true when the timer started running.
    pub fn start(&mut self) -> bool {
        if self.is_running() {
            return false;
        }
        let remaining = self.remaining_ms();
        if remaining <= 0 {
            return false;
        }
        self.ends_at_ms = Some(now_unix_ms().saturating_add(remaining));
        true
    }

    pub fn pause(&mut self) {
        if self.ends_at_ms.is_some() {
            let remaining = self.remaining_ms();
            if remaining <= 0 {
                self.reset();
            } else {
                self.remaining_ms = remaining;
                self.ends_at_ms = None;
            }
        }
    }

    pub fn reset(&mut self) {
        self.remaining_ms = (self.total_seconds as i64).saturating_mul(1000);
        self.ends_at_ms = None;
    }

    /// Returns true exactly once when a running timer reaches zero.
    pub fn tick(&mut self) -> bool {
        if self.ends_at_ms.is_some() && self.remaining_ms() <= 0 {
            self.reset();
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Default)]
pub struct TimerManager {
    timers: Vec<TimerEntry>,
    next_id: u64,
}

impl TimerManager {
    pub fn load() -> Self {
        let mut timers = data_file("timers.json")
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|content| serde_json::from_str::<Vec<TimerEntry>>(&content).ok())
            .unwrap_or_default();
        for timer in &mut timers {
            timer.total_seconds = timer.total_seconds.clamp(1, MAX_TIMER_SECONDS);
            let max_ms = (timer.total_seconds as i64).saturating_mul(1000);
            timer.remaining_ms = timer.remaining_ms.clamp(0, max_ms);
        }
        let next_id = timers
            .iter()
            .map(|timer| timer.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        Self { timers, next_id }
    }

    pub fn timers(&self) -> &[TimerEntry] {
        &self.timers
    }

    pub fn sync_systemd_timers(&self) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        systemd::sync_all_timers(&self.timers)?;

        Ok(())
    }

    pub fn add(&mut self, total_seconds: u64, label: String) -> Result<(), String> {
        if total_seconds == 0 {
            return Err("Please enter a duration greater than 0 seconds.".to_owned());
        }

        let label = label.trim();
        let label = if label.is_empty() { "Timer" } else { label };
        let timer = TimerEntry::new(self.next_id, label.to_owned(), total_seconds);
        self.next_id = self.next_id.saturating_add(1);
        self.timers.push(timer);
        self.save()
    }

    pub fn start(&mut self, index: usize) -> Result<(), String> {
        let timer = self
            .timers
            .get_mut(index)
            .ok_or_else(|| "The selected timer no longer exists.".to_owned())?;
        if !timer.start() {
            return Err("The timer is already running or has no time left.".to_owned());
        }
        let timer = timer.clone();
        self.save()?;
        sync_systemd_timer(&timer).map_err(|error| {
            format!("Timer was started, but its systemd timer could not be enabled: {error}")
        })
    }

    pub fn pause(&mut self, index: usize) -> Result<(), String> {
        let timer = self
            .timers
            .get_mut(index)
            .ok_or_else(|| "The selected timer no longer exists.".to_owned())?;
        timer.pause();
        let timer = timer.clone();
        self.save()?;
        remove_systemd_timer(timer.id).map_err(|error| {
            format!("Timer was paused, but its systemd timer could not be removed: {error}")
        })
    }

    pub fn reset(&mut self, index: usize) -> Result<(), String> {
        let timer = self
            .timers
            .get_mut(index)
            .ok_or_else(|| "The selected timer no longer exists.".to_owned())?;
        timer.reset();
        let timer = timer.clone();
        self.save()?;
        remove_systemd_timer(timer.id).map_err(|error| {
            format!("Timer was reset, but its systemd timer could not be removed: {error}")
        })
    }

    pub fn remove(&mut self, index: usize) -> Result<(), String> {
        if index >= self.timers.len() {
            return Err("The selected timer no longer exists.".to_owned());
        }
        let removed = self.timers.remove(index);
        self.save()?;
        remove_systemd_timer(removed.id).map_err(|error| {
            format!("Timer was deleted, but its systemd timer could not be removed: {error}")
        })
    }

    /// Advances all timers and returns the labels of timers that just finished.
    pub fn tick(&mut self) -> Vec<String> {
        let mut finished = Vec::new();
        for timer in &mut self.timers {
            if timer.tick() {
                finished.push((timer.id, timer.label.clone()));
            }
        }
        if !finished.is_empty() {
            let _ = self.save();
            for (id, _) in &finished {
                let _ = remove_systemd_timer(*id);
            }
        }
        finished.into_iter().map(|(_, label)| label).collect()
    }

    /// Finalizes a timer that was triggered by its systemd unit.
    pub fn finish_triggered(&mut self, id: u64) -> Option<String> {
        let timer = self.timers.iter_mut().find(|timer| timer.id == id)?;
        timer.reset();
        let label = timer.label.clone();
        let _ = self.save();
        let _ = remove_systemd_timer(id);
        Some(label)
    }

    fn save(&self) -> Result<(), String> {
        let Some(path) = data_file("timers.json") else {
            return Err("No user data directory found; timers could not be saved.".to_owned());
        };
        let parent = path
            .parent()
            .ok_or_else(|| "Invalid storage path for timers.".to_owned())?;
        fs::create_dir_all(parent)
            .map_err(|error| format!("Could not save timers: {error}"))?;

        let data = serde_json::to_vec_pretty(&self.timers)
            .map_err(|error| format!("Could not serialize timers: {error}"))?;
        let mut temporary = path.clone();
        temporary.set_extension("json.tmp");
        fs::write(&temporary, data)
            .map_err(|error| format!("Could not write timers: {error}"))?;
        fs::rename(&temporary, &path)
            .map_err(|error| format!("Could not finalize the timers file: {error}"))?;
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct Stopwatch {
    accumulated: Duration,
    started_at: Option<Instant>,
}

impl Stopwatch {
    pub fn start(&mut self) {
        if self.started_at.is_none() {
            self.started_at = Some(Instant::now());
        }
    }

    pub fn pause(&mut self) {
        if let Some(start) = self.started_at.take() {
            self.accumulated = self.accumulated.saturating_add(start.elapsed());
        }
    }

    pub fn reset(&mut self) {
        self.accumulated = Duration::ZERO;
        self.started_at = None;
    }

    pub fn is_running(&self) -> bool {
        self.started_at.is_some()
    }

    pub fn elapsed(&self) -> Duration {
        match self.started_at {
            Some(start) => self.accumulated.saturating_add(start.elapsed()),
            None => self.accumulated,
        }
    }

    pub fn display(&self) -> String {
        format_stopwatch(self.elapsed())
    }
}

fn format_hms(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let hours = seconds / 3_600;
    let minutes = (seconds % 3_600) / 60;
    let seconds = seconds % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

fn format_stopwatch(duration: Duration) -> String {
    let total_ms = duration.as_millis();
    let centiseconds = (total_ms / 10) % 100;
    let seconds = (total_ms / 1_000) % 60;
    let minutes = (total_ms / 60_000) % 60;
    let hours = total_ms / 3_600_000;
    format!("{hours:02}:{minutes:02}:{seconds:02}.{centiseconds:02}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Alarm {
    pub id: u64,
    pub hour: u32,
    pub minute: u32,
    pub label: String,
    pub enabled: bool,
    #[serde(default)]
    pub repeat_daily: bool,
    #[serde(default)]
    pub scheduled_date: Option<NaiveDate>,
    #[serde(skip)]
    last_fired_date: Option<NaiveDate>,
}

fn next_alarm_date(hour: u32, minute: u32) -> NaiveDate {
    let now = Local::now();
    let today = now.date_naive();
    match today.and_hms_opt(hour, minute, 0) {
        Some(today_time) if today_time > now.naive_local() => today,
        _ => today + ChronoDuration::days(1),
    }
}

#[derive(Debug, Default)]
pub struct AlarmManager {
    alarms: Vec<Alarm>,
    next_id: u64,
}

impl AlarmManager {
    pub fn load() -> Self {
        let mut alarms = data_file("alarms.json")
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|content| serde_json::from_str::<Vec<Alarm>>(&content).ok())
            .unwrap_or_default();
        for alarm in &mut alarms {
            if !alarm.repeat_daily && alarm.scheduled_date.is_none() {
                alarm.scheduled_date = Some(next_alarm_date(alarm.hour, alarm.minute));
            }
        }
        let next_id = alarms.iter().map(|alarm| alarm.id).max().unwrap_or(0).saturating_add(1);
        Self { alarms, next_id }
    }

    pub fn alarms(&self) -> &[Alarm] {
        &self.alarms
    }

    pub fn sync_systemd_timers(&self) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        systemd::sync_all(&self.alarms)?;

        Ok(())
    }

    pub fn add(&mut self, hour: i32, minute: i32, label: String, repeat_daily: bool) -> Result<(), String> {
        if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) {
            return Err("Please choose a valid time.".to_owned());
        }

        let label = label.trim();
        let label = if label.is_empty() { "Alarm" } else { label };
        let scheduled_date = if repeat_daily {
            None
        } else {
            Some(next_alarm_date(hour as u32, minute as u32))
        };
        let alarm = Alarm {
            id: self.next_id,
            hour: hour as u32,
            minute: minute as u32,
            label: label.to_owned(),
            enabled: true,
            repeat_daily,
            scheduled_date,
            last_fired_date: None,
        };
        self.next_id = self.next_id.saturating_add(1);
        self.alarms.push(alarm.clone());
        self.save()?;
        sync_systemd_alarm(&alarm).map_err(|error| format!("Alarm was saved, but its systemd timer could not be enabled: {error}"))
    }

    pub fn toggle(&mut self, index: usize, enabled: bool) -> Result<(), String> {
        let alarm = self
            .alarms
            .get_mut(index)
            .ok_or_else(|| "The selected alarm no longer exists.".to_owned())?;
        alarm.enabled = enabled;
        if enabled {
            alarm.last_fired_date = None;
            if !alarm.repeat_daily {
                alarm.scheduled_date = Some(next_alarm_date(alarm.hour, alarm.minute));
            }
        }
        let alarm = alarm.clone();
        self.save()?;
        sync_systemd_alarm(&alarm).map_err(|error| format!("Alarm settings were saved, but its systemd timer could not be updated: {error}"))
    }

    pub fn remove(&mut self, index: usize) -> Result<(), String> {
        if index >= self.alarms.len() {
            return Err("The selected alarm no longer exists.".to_owned());
        }
        let removed = self.alarms.remove(index);
        self.save()?;
        remove_systemd_alarm(removed.id).map_err(|error| format!("Alarm was deleted, but its systemd timer could not be removed: {error}"))
    }

    /// Fires all alarms that are due now or that were triggered by systemd.
    /// One-shot alarms are removed after they fire; daily alarms stay.
    pub fn fire(&mut self, now: DateTime<Local>, triggered_id: Option<u64>) -> Vec<String> {
        let today = now.date_naive();
        let hour = now.hour();
        let minute = now.minute();
        let now_naive = now.naive_local();
        let mut fired: Vec<(u64, String, bool)> = Vec::new();

        for alarm in &mut self.alarms {
            if !alarm.enabled {
                continue;
            }
            let triggered = triggered_id == Some(alarm.id);
            let due_by_clock = alarm.hour == hour
                && alarm.minute == minute
                && alarm.last_fired_date != Some(today);
            let overdue_one_shot = if alarm.repeat_daily {
                false
            } else {
                let date = alarm.scheduled_date.unwrap_or(today);
                date.and_hms_opt(alarm.hour, alarm.minute, 0)
                    .map(|scheduled| {
                        scheduled <= now_naive && alarm.last_fired_date != Some(date)
                    })
                    .unwrap_or(false)
            };
            if triggered || due_by_clock || overdue_one_shot {
                alarm.last_fired_date = Some(today);
                fired.push((alarm.id, alarm.label.clone(), alarm.repeat_daily));
            }
        }

        let removed_ids: Vec<u64> = fired
            .iter()
            .filter(|(_, _, repeat_daily)| !repeat_daily)
            .map(|(id, _, _)| *id)
            .collect();
        if !removed_ids.is_empty() {
            self.alarms.retain(|alarm| !removed_ids.contains(&alarm.id));
            let _ = self.save();
            for id in &removed_ids {
                let _ = remove_systemd_alarm(*id);
            }
        }

        fired.into_iter().map(|(_, label, _)| label).collect()
    }

    fn save(&self) -> Result<(), String> {
        let Some(path) = data_file("alarms.json") else {
            return Err("No user data directory found; alarms could not be saved.".to_owned());
        };
        let parent = path
            .parent()
            .ok_or_else(|| "Invalid storage path for alarms.".to_owned())?;
        fs::create_dir_all(parent)
            .map_err(|error| format!("Could not save alarms: {error}"))?;

        let data = serde_json::to_vec_pretty(&self.alarms)
            .map_err(|error| format!("Could not serialize alarms: {error}"))?;
        let mut temporary = path.clone();
        temporary.set_extension("json.tmp");
        fs::write(&temporary, data)
            .map_err(|error| format!("Could not write alarms: {error}"))?;
        fs::rename(&temporary, &path)
            .map_err(|error| format!("Could not finalize the alarms file: {error}"))?;
        Ok(())
    }
}


pub fn systemd_supported() -> bool {
    cfg!(target_os = "linux")
}

fn sync_systemd_alarm(alarm: &Alarm) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return systemd::sync_alarm(alarm);
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = alarm;
        Ok(())
    }
}

fn remove_systemd_alarm(id: u64) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return systemd::remove_alarm(id);
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = id;
        Ok(())
    }
}

fn sync_systemd_timer(timer: &TimerEntry) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return systemd::sync_timer(timer);
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = timer;
        Ok(())
    }
}

fn remove_systemd_timer(id: u64) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return systemd::remove_timer(id);
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = id;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod systemd {
    use super::{Alarm, TimerEntry};
    use chrono::{Local, TimeZone};
    use std::env;
    use std::fs;
    use std::path::{Path, PathBuf};
    use zbus::blocking::{Connection, Proxy};

    const ALARM_PREFIX: &str = "ganbattea-alarm-";
    const TIMER_PREFIX: &str = "ganbattea-timer-";

    #[derive(Clone, Copy)]
    enum UnitKind {
        Alarm,
        Timer,
    }

    impl UnitKind {
        fn prefix(self) -> &'static str {
            match self {
                Self::Alarm => ALARM_PREFIX,
                Self::Timer => TIMER_PREFIX,
            }
        }

        fn noun(self) -> &'static str {
            match self {
                Self::Alarm => "alarm",
                Self::Timer => "timer",
            }
        }

        fn trigger_argument(self) -> &'static str {
            match self {
                Self::Alarm => "--alarm-trigger",
                Self::Timer => "--timer-trigger",
            }
        }
    }

    fn unit_directory() -> Result<PathBuf, String> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "Could not determine the home directory for systemd units.".to_owned())?;
        Ok(home.join(".config").join("systemd").join("user"))
    }

    fn manager_proxy(connection: &Connection) -> Result<Proxy<'_>, String> {
        Proxy::new(
            connection,
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
        )
        .map_err(|error| format!("Could not access the systemd user manager: {error}"))
    }

    fn unit_names(kind: UnitKind, id: u64) -> (String, String) {
        let base = format!("{}{id}", kind.prefix());
        (format!("{base}.service"), format!("{base}.timer"))
    }

    fn write_unit(directory: &Path, name: &str, contents: &str) -> Result<(), String> {
        let path = directory.join(name);
        let temporary = directory.join(format!(".{name}.{}.tmp", std::process::id()));
        fs::write(&temporary, contents)
            .map_err(|error| format!("Could not write systemd unit {name}: {error}"))?;
        fs::rename(&temporary, &path)
            .map_err(|error| format!("Could not install systemd unit {name}: {error}"))
    }

    fn systemd_quote(value: &str) -> String {
        let escaped = value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$");
        format!("\"{escaped}\"")
    }

    fn shell_quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\\''"))
    }

    fn service_contents(kind: UnitKind, id: u64) -> Result<String, String> {
        let launch_command = if env::var_os("FLATPAK_ID").is_some() {
            "/usr/bin/flatpak run de.ganbattea.app".to_owned()
        } else {
            let executable = env::current_exe()
                .map_err(|error| format!("Could not locate the Ganbattea executable: {error}"))?;
            let executable = executable
                .to_str()
                .ok_or_else(|| "The Ganbattea executable path is not valid UTF-8.".to_owned())?;
            shell_quote(executable)
        };

        let script = format!(
            "if /usr/bin/pgrep -u __GANBATTE_UID__ -x ganbattea >/dev/null 2>&1; then exit 0; fi; /usr/bin/systemd-run --user --no-block {launch_command} {} {id}",
            kind.trigger_argument()
        );
        let script = systemd_quote(&script).replace("__GANBATTE_UID__", "%U");

        Ok(format!(
            "[Unit]\nDescription=Launch Ganbattea for {} {id}\n\n[Service]\nType=oneshot\nExecStart=/bin/sh -c {script}\n",
            kind.noun()
        ))
    }

    fn timer_contents(kind: UnitKind, id: u64, calendar: &str, service_name: &str) -> String {
        let description = match kind {
            UnitKind::Alarm => format!("Daily Ganbattea alarm {id}"),
            UnitKind::Timer => format!("Ganbattea countdown timer {id}"),
        };
        format!(
            "[Unit]\nDescription={description}\n\n[Timer]\nOnCalendar={calendar}\nAccuracySec=1s\nPersistent=true\nUnit={service_name}\n\n[Install]\nWantedBy=timers.target\n"
        )
    }

    fn sync_with_proxy(
        proxy: &Proxy<'_>,
        directory: &Path,
        kind: UnitKind,
        id: u64,
        enabled: bool,
        calendar: impl FnOnce() -> Result<String, String>,
    ) -> Result<(), String> {
        let (service_name, timer_name) = unit_names(kind, id);
        let service_path = directory.join(&service_name);
        let timer_path = directory.join(&timer_name);

        if !enabled {
            let _ = proxy.call_method("StopUnit", &(timer_name.as_str(), "replace"));
            if timer_path.exists() {
                proxy.call_method(
                    "DisableUnitFiles",
                    &(vec![timer_name.clone()], false),
                )
                .map_err(|error| format!("Could not disable systemd timer {timer_name}: {error}"))?;
            }
            if timer_path.exists() {
                fs::remove_file(&timer_path)
                    .map_err(|error| format!("Could not remove systemd timer {timer_name}: {error}"))?;
            }
            if service_path.exists() {
                fs::remove_file(&service_path)
                    .map_err(|error| format!("Could not remove systemd service {service_name}: {error}"))?;
            }
            proxy.call_method("Reload", &())
                .map_err(|error| format!("Could not reload the systemd user manager: {error}"))?;
            return Ok(());
        }

        let service = service_contents(kind, id)?;
        let calendar = calendar()?;
        write_unit(directory, &service_name, &service)?;
        write_unit(directory, &timer_name, &timer_contents(kind, id, &calendar, &service_name))?;

        proxy.call_method("Reload", &())
            .map_err(|error| format!("Could not reload the systemd user manager: {error}"))?;
        proxy.call_method(
            "EnableUnitFiles",
            &(vec![timer_name.clone()], false, true),
        )
        .map_err(|error| format!("Could not enable systemd timer {timer_name}: {error}"))?;
        proxy.call_method("StartUnit", &(timer_name.as_str(), "replace"))
            .map_err(|error| format!("Could not start systemd timer {timer_name}: {error}"))?;

        Ok(())
    }

    fn alarm_calendar(alarm: &Alarm) -> String {
        if alarm.repeat_daily {
            format!("*-*-* {:02}:{:02}:00", alarm.hour, alarm.minute)
        } else {
            let date = alarm.scheduled_date.unwrap_or_else(|| Local::now().date_naive());
            format!("{} {:02}:{:02}:00", date.format("%Y-%m-%d"), alarm.hour, alarm.minute)
        }
    }

    fn timer_calendar(timer: &TimerEntry) -> Result<String, String> {
        let ends_at_ms = timer
            .ends_at_ms()
            .ok_or_else(|| "The countdown timer is not running.".to_owned())?;
        let ends_at_seconds = (ends_at_ms.max(0) as u64).saturating_add(999) / 1000;
        let ends_at = Local
            .timestamp_opt(ends_at_seconds as i64, 0)
            .single()
            .ok_or_else(|| "Could not convert the timer end time to local time.".to_owned())?;
        Ok(ends_at.format("%Y-%m-%d %H:%M:%S").to_string())
    }

    fn sync_alarm_with_proxy(
        proxy: &Proxy<'_>,
        directory: &Path,
        alarm: &Alarm,
    ) -> Result<(), String> {
        sync_with_proxy(proxy, directory, UnitKind::Alarm, alarm.id, alarm.enabled, || {
            Ok(alarm_calendar(alarm))
        })
    }

    fn sync_timer_with_proxy(
        proxy: &Proxy<'_>,
        directory: &Path,
        timer: &TimerEntry,
    ) -> Result<(), String> {
        sync_with_proxy(proxy, directory, UnitKind::Timer, timer.id, timer.is_running(), || {
            timer_calendar(timer)
        })
    }

    fn remove_with_proxy(
        proxy: &Proxy<'_>,
        directory: &Path,
        kind: UnitKind,
        id: u64,
    ) -> Result<(), String> {
        let (service_name, timer_name) = unit_names(kind, id);
        let service_path = directory.join(&service_name);
        let timer_path = directory.join(&timer_name);

        let _ = proxy.call_method("StopUnit", &(timer_name.as_str(), "replace"));
        if timer_path.exists() {
            proxy.call_method(
                "DisableUnitFiles",
                &(vec![timer_name.clone()], false),
            )
            .map_err(|error| format!("Could not disable systemd timer {timer_name}: {error}"))?;
            fs::remove_file(&timer_path)
                .map_err(|error| format!("Could not remove systemd timer {timer_name}: {error}"))?;
        }
        if service_path.exists() {
            fs::remove_file(&service_path)
                .map_err(|error| format!("Could not remove systemd service {service_name}: {error}"))?;
        }

        proxy.call_method("Reload", &())
            .map_err(|error| format!("Could not reload the systemd user manager: {error}"))?;
        Ok(())
    }

    pub fn sync_all(alarms: &[Alarm]) -> Result<(), String> {
        let directory = unit_directory()?;
        fs::create_dir_all(&directory)
            .map_err(|error| format!("Could not create the systemd user-unit directory: {error}"))?;

        let connection = Connection::session()
            .map_err(|error| format!("Could not connect to the systemd user manager: {error}"))?;
        let proxy = manager_proxy(&connection)?;

        for alarm in alarms {
            sync_alarm_with_proxy(&proxy, &directory, alarm)?;
        }

        Ok(())
    }

    pub fn sync_all_timers(timers: &[TimerEntry]) -> Result<(), String> {
        if !timers.iter().any(|timer| timer.is_running()) {
            return Ok(());
        }

        let directory = unit_directory()?;
        fs::create_dir_all(&directory)
            .map_err(|error| format!("Could not create the systemd user-unit directory: {error}"))?;

        let connection = Connection::session()
            .map_err(|error| format!("Could not connect to the systemd user manager: {error}"))?;
        let proxy = manager_proxy(&connection)?;

        for timer in timers.iter().filter(|timer| timer.is_running()) {
            sync_timer_with_proxy(&proxy, &directory, timer)?;
        }

        Ok(())
    }

    pub fn sync_alarm(alarm: &Alarm) -> Result<(), String> {
        let directory = unit_directory()?;
        fs::create_dir_all(&directory)
            .map_err(|error| format!("Could not create the systemd user-unit directory: {error}"))?;

        let connection = Connection::session()
            .map_err(|error| format!("Could not connect to the systemd user manager: {error}"))?;
        let proxy = manager_proxy(&connection)?;
        sync_alarm_with_proxy(&proxy, &directory, alarm)
    }

    pub fn sync_timer(timer: &TimerEntry) -> Result<(), String> {
        let directory = unit_directory()?;
        fs::create_dir_all(&directory)
            .map_err(|error| format!("Could not create the systemd user-unit directory: {error}"))?;

        let connection = Connection::session()
            .map_err(|error| format!("Could not connect to the systemd user manager: {error}"))?;
        let proxy = manager_proxy(&connection)?;
        sync_timer_with_proxy(&proxy, &directory, timer)
    }

    pub fn remove_alarm(id: u64) -> Result<(), String> {
        let directory = unit_directory()?;
        let (service_name, timer_name) = unit_names(UnitKind::Alarm, id);
        if !directory.join(&service_name).exists() && !directory.join(&timer_name).exists() {
            return Ok(());
        }

        let connection = Connection::session()
            .map_err(|error| format!("Could not connect to the systemd user manager: {error}"))?;
        let proxy = manager_proxy(&connection)?;
        remove_with_proxy(&proxy, &directory, UnitKind::Alarm, id)
    }

    pub fn remove_timer(id: u64) -> Result<(), String> {
        let directory = unit_directory()?;
        let (service_name, timer_name) = unit_names(UnitKind::Timer, id);
        if !directory.join(&service_name).exists() && !directory.join(&timer_name).exists() {
            return Ok(());
        }

        let connection = Connection::session()
            .map_err(|error| format!("Could not connect to the systemd user manager: {error}"))?;
        let proxy = manager_proxy(&connection)?;
        remove_with_proxy(&proxy, &directory, UnitKind::Timer, id)
    }
}

fn data_file(file_name: &str) -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let base = env::var_os("APPDATA").map(PathBuf::from);

    #[cfg(target_os = "macos")]
    let base = env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join("Library").join("Application Support"));

    #[cfg(all(unix, not(target_os = "macos")))]
    let base = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(PathBuf::from).map(|home| home.join(".local").join("share")));

    base.map(|directory| directory.join("Ganbattea").join(file_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_counts_down_and_can_pause() {
        let mut timer = TimerEntry::new(1, "Test".to_owned(), 90);
        assert_eq!(timer.display(), "00:01:30");
        assert!(timer.start());
        std::thread::sleep(Duration::from_millis(30));
        timer.pause();
        assert!(!timer.is_running());
        assert!(timer.remaining_ms() <= 90_000);
        assert!(timer.remaining_ms() > 0);
    }

    #[test]
    fn multiple_timers_track_remaining_time_separately() {
        let mut first = TimerEntry::new(1, "First".to_owned(), 120);
        let mut second = TimerEntry::new(2, "Second".to_owned(), 60);
        assert!(first.start());
        assert!(!second.is_running());
        assert_eq!(second.remaining_ms(), 60_000);
        assert!(second.start());
        assert!(first.is_running() && second.is_running());
        assert_eq!(second.display(), "00:01:00");
        second.pause();
        assert!(first.is_running());
        assert!(!second.is_running());
        assert!(second.remaining_ms() <= 60_000);
    }

    #[test]
    fn timer_finishes_once_and_resets() {
        let mut timer = TimerEntry::new(1, "Test".to_owned(), 1);
        timer.remaining_ms = 20;
        assert!(timer.start());
        std::thread::sleep(Duration::from_millis(40));
        assert!(timer.tick());
        assert!(!timer.tick());
        assert!(!timer.is_running());
        assert_eq!(timer.display(), "00:00:01");
    }

    #[test]
    fn stopwatch_can_pause_and_resume() {
        let mut stopwatch = Stopwatch::default();
        stopwatch.start();
        std::thread::sleep(Duration::from_millis(20));
        stopwatch.pause();
        let saved = stopwatch.elapsed();
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(stopwatch.elapsed(), saved);
        stopwatch.start();
        assert!(stopwatch.is_running());
    }

    #[test]
    fn timer_display_formats_hours() {
        let timer = TimerEntry::new(1, "Test".to_owned(), 3_661);
        assert_eq!(timer.display(), "01:01:01");
    }
}
