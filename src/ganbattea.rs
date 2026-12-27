use crate::clockwork::{systemd_supported, AlarmManager, Stopwatch, TimerManager};
use chrono::Local;
use cxx_qt::CxxQtType;
use core::pin::Pin;
use cxx_qt_lib::QString;

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qproperty(QString, timers_json, cxx_name = "timersJson")]
        #[qproperty(bool, systemd_timers_enabled, cxx_name = "systemdTimersEnabled")]
        #[qproperty(QString, stopwatch_display, cxx_name = "stopwatchDisplay")]
        #[qproperty(bool, stopwatch_running, cxx_name = "stopwatchRunning")]
        #[qproperty(QString, stopwatch_laps_json, cxx_name = "stopwatchLapsJson")]
        #[qproperty(QString, alarms_json, cxx_name = "alarmsJson")]
        #[qproperty(QString, status_message, cxx_name = "statusMessage")]
        #[qproperty(i32, alarm_event, cxx_name = "alarmEvent")]
        #[qproperty(QString, alarm_event_text, cxx_name = "alarmEventText")]
        #[qproperty(bool, systemd_alarms_enabled, cxx_name = "systemdAlarmsEnabled")]
        #[qproperty(bool, alarm_launch, cxx_name = "alarmLaunch")]
        type Ganbattea = super::GanbatteaRust;

        #[qinvokable]
        #[cxx_name = "addTimer"]
        fn add_timer(self: Pin<&mut Self>, total_seconds: i32, label: &QString);
        #[qinvokable]
        #[cxx_name = "startTimer"]
        fn start_timer(self: Pin<&mut Self>, index: i32);
        #[qinvokable]
        #[cxx_name = "pauseTimer"]
        fn pause_timer(self: Pin<&mut Self>, index: i32);
        #[qinvokable]
        #[cxx_name = "resetTimer"]
        fn reset_timer(self: Pin<&mut Self>, index: i32);
        #[qinvokable]
        #[cxx_name = "removeTimer"]
        fn remove_timer(self: Pin<&mut Self>, index: i32);
        #[qinvokable]
        #[cxx_name = "timerTick"]
        fn timer_tick(self: Pin<&mut Self>);

        #[qinvokable]
        #[cxx_name = "startStopwatch"]
        fn start_stopwatch(self: Pin<&mut Self>);
        #[qinvokable]
        #[cxx_name = "pauseStopwatch"]
        fn pause_stopwatch(self: Pin<&mut Self>);
        #[qinvokable]
        #[cxx_name = "resetStopwatch"]
        fn reset_stopwatch(self: Pin<&mut Self>);
        #[qinvokable]
        #[cxx_name = "lapStopwatch"]
        fn lap_stopwatch(self: Pin<&mut Self>);

        #[qinvokable]
        #[cxx_name = "addAlarm"]
        fn add_alarm(self: Pin<&mut Self>, hour: i32, minute: i32, label: &QString, repeat_daily: bool);
        #[qinvokable]
        #[cxx_name = "toggleAlarm"]
        fn toggle_alarm(self: Pin<&mut Self>, index: i32, enabled: bool);
        #[qinvokable]
        #[cxx_name = "removeAlarm"]
        fn remove_alarm(self: Pin<&mut Self>, index: i32);
        #[qinvokable]
        #[cxx_name = "checkAlarms"]
        fn check_alarms(self: Pin<&mut Self>);
    }
}

pub struct GanbatteaRust {
    timers_json: QString,
    systemd_timers_enabled: bool,
    stopwatch_display: QString,
    stopwatch_running: bool,
    stopwatch_laps_json: QString,
    alarms_json: QString,
    status_message: QString,
    alarm_event: i32,
    alarm_event_text: QString,
    systemd_alarms_enabled: bool,
    alarm_launch: bool,
    stopwatch: Stopwatch,
    stopwatch_laps: Vec<String>,
    alarms: AlarmManager,
    timers: TimerManager,
}

fn trigger_id_from_args(flag: &str) -> Option<u64> {
    let mut args = std::env::args().skip(1);
    while let Some(argument) = args.next() {
        if argument == flag {
            return args.next().and_then(|value| value.parse::<u64>().ok());
        }
    }
    None
}

fn alarm_trigger_id_from_args() -> Option<u64> {
    trigger_id_from_args("--alarm-trigger")
}

fn timer_trigger_id_from_args() -> Option<u64> {
    trigger_id_from_args("--timer-trigger")
}

fn timers_state_json(timers: &TimerManager) -> String {
    let items: Vec<serde_json::Value> = timers
        .timers()
        .iter()
        .map(|timer| {
            serde_json::json!({
                "id": timer.id,
                "label": timer.label,
                "running": timer.is_running(),
                "display": timer.display(),
                "remainingMs": timer.remaining_ms(),
                "endsAtMs": timer.ends_at_ms(),
                "totalSeconds": timer.total_seconds,
            })
        })
        .collect();
    serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_owned())
}

impl Default for GanbatteaRust {
    fn default() -> Self {
        let mut alarms = AlarmManager::load();
        let alarm_trigger_id = alarm_trigger_id_from_args();
        let fired_alarm_labels = alarms.fire(Local::now(), alarm_trigger_id);
        let alarm_systemd_result = alarms.sync_systemd_timers();
        let systemd_alarms_enabled = systemd_supported() && alarm_systemd_result.is_ok();

        let mut timers = TimerManager::load();
        let timer_trigger_id = timer_trigger_id_from_args();
        let fired_timer_label = timer_trigger_id.and_then(|id| timers.finish_triggered(id));
        let overdue_timer_labels = timers.tick();
        let timer_systemd_result = timers.sync_systemd_timers();
        let systemd_timers_enabled = systemd_supported() && timer_systemd_result.is_ok();

        let status_message = match (alarm_systemd_result, timer_systemd_result) {
            (Ok(()), Ok(())) => "Ready for your next moment of focus.".to_owned(),
            (Err(error), _) => format!("Systemd alarm scheduling unavailable: {error}"),
            (_, Err(error)) => format!("Systemd timer scheduling unavailable: {error}"),
        };

        let mut alarm_labels = fired_alarm_labels;
        if alarm_trigger_id.is_some() && alarm_labels.is_empty() {
            alarm_labels.push("Alarm".to_owned());
        }
        if let Some(label) = fired_timer_label {
            alarm_labels.push(label);
        }
        alarm_labels.extend(overdue_timer_labels);

        let alarm_event_text = if !alarm_labels.is_empty() {
            format!("Time for: {}", alarm_labels.join(", "))
        } else {
            String::new()
        };
        let alarm_launch = alarm_trigger_id.is_some()
            || timer_trigger_id.is_some()
            || !alarm_labels.is_empty();
        let alarms_json = serde_json::to_string(alarms.alarms()).unwrap_or_else(|_| "[]".to_owned());
        let timers_json = timers_state_json(&timers);

        Self {
            timers_json: QString::from(timers_json),
            systemd_timers_enabled,
            stopwatch_display: QString::from("00:00:00.00"),
            stopwatch_running: false,
            stopwatch_laps_json: QString::from("[]"),
            alarms_json: QString::from(alarms_json),
            status_message: QString::from(status_message),
            alarm_event: if alarm_labels.is_empty() { 0 } else { 1 },
            alarm_event_text: QString::from(alarm_event_text),
            systemd_alarms_enabled,
            alarm_launch,
            stopwatch: Stopwatch::default(),
            stopwatch_laps: Vec::new(),
            alarms,
            timers,
        }
    }
}

impl qobject::Ganbattea {
    pub fn add_timer(mut self: Pin<&mut Self>, total_seconds: i32, label: &QString) {
        let result = if total_seconds <= 0 {
            Err("Please enter a duration greater than 0 seconds.".to_owned())
        } else {
            self.as_mut().rust_mut().timers.add(total_seconds as u64, label.to_string())
        };
        self.as_mut().set_systemd_timers_enabled(systemd_supported() && result.is_ok());
        self.as_mut().refresh_timers();
        match result {
            Ok(()) => self.set_status_message(QString::from("Timer saved.")),
            Err(error) => self.set_status_message(QString::from(error)),
        }
    }

    pub fn start_timer(mut self: Pin<&mut Self>, index: i32) {
        let result = if index < 0 {
            Err("Invalid timer entry.".to_owned())
        } else {
            self.as_mut().rust_mut().timers.start(index as usize)
        };
        self.as_mut().set_systemd_timers_enabled(systemd_supported() && result.is_ok());
        self.as_mut().refresh_timers();
        match result {
            Ok(()) => self.set_status_message(QString::from("Timer started and scheduled.")),
            Err(error) => self.set_status_message(QString::from(error)),
        }
    }

    pub fn pause_timer(mut self: Pin<&mut Self>, index: i32) {
        let result = if index < 0 {
            Err("Invalid timer entry.".to_owned())
        } else {
            self.as_mut().rust_mut().timers.pause(index as usize)
        };
        self.as_mut().set_systemd_timers_enabled(systemd_supported() && result.is_ok());
        self.as_mut().refresh_timers();
        match result {
            Ok(()) => self.set_status_message(QString::from("Timer paused.")),
            Err(error) => self.set_status_message(QString::from(error)),
        }
    }

    pub fn reset_timer(mut self: Pin<&mut Self>, index: i32) {
        let result = if index < 0 {
            Err("Invalid timer entry.".to_owned())
        } else {
            self.as_mut().rust_mut().timers.reset(index as usize)
        };
        self.as_mut().set_systemd_timers_enabled(systemd_supported() && result.is_ok());
        self.as_mut().refresh_timers();
        match result {
            Ok(()) => self.set_status_message(QString::from("Timer reset.")),
            Err(error) => self.set_status_message(QString::from(error)),
        }
    }

    pub fn remove_timer(mut self: Pin<&mut Self>, index: i32) {
        let result = if index < 0 {
            Err("Invalid timer entry.".to_owned())
        } else {
            self.as_mut().rust_mut().timers.remove(index as usize)
        };
        self.as_mut().set_systemd_timers_enabled(systemd_supported() && result.is_ok());
        self.as_mut().refresh_timers();
        match result {
            Ok(()) => self.set_status_message(QString::from("Timer deleted.")),
            Err(error) => self.set_status_message(QString::from(error)),
        }
    }

    pub fn timer_tick(mut self: Pin<&mut Self>) {
        let finished = self.as_mut().rust_mut().timers.tick();
        self.as_mut().refresh_stopwatch();
        if !finished.is_empty() {
            self.as_mut().refresh_timers();
            self.as_mut().set_status_message(QString::from("Time's up!"));
            let text = format!("Time for: {}", finished.join(", "));
            let event = *self.alarm_event() + 1;
            self.as_mut().set_alarm_event_text(QString::from(text));
            self.as_mut().set_alarm_event(event);
        }
    }

    pub fn start_stopwatch(mut self: Pin<&mut Self>) {
        self.as_mut().rust_mut().stopwatch.start();
        self.as_mut().refresh_stopwatch();
        self.set_status_message(QString::from("Stopwatch running."));
    }

    pub fn pause_stopwatch(mut self: Pin<&mut Self>) {
        self.as_mut().rust_mut().stopwatch.pause();
        self.as_mut().refresh_stopwatch();
        self.set_status_message(QString::from("Stopwatch paused."));
    }

    pub fn reset_stopwatch(mut self: Pin<&mut Self>) {
        let mut rust = self.as_mut().rust_mut();
        rust.stopwatch.reset();
        rust.stopwatch_laps.clear();
        self.as_mut().set_stopwatch_laps_json(QString::from("[]"));
        self.as_mut().refresh_stopwatch();
        self.set_status_message(QString::from("Stopwatch reset."));
    }

    pub fn lap_stopwatch(mut self: Pin<&mut Self>) {
        let json = {
            let mut rust = self.as_mut().rust_mut();
            let lap = rust.stopwatch.display();
            rust.stopwatch_laps.push(lap);
            serde_json::to_string(&rust.stopwatch_laps).unwrap_or_else(|_| "[]".to_owned())
        };
        self.as_mut().set_stopwatch_laps_json(QString::from(json));
        self.set_status_message(QString::from("Lap recorded."));
    }

    pub fn add_alarm(mut self: Pin<&mut Self>, hour: i32, minute: i32, label: &QString, repeat_daily: bool) {
        let result = self.as_mut().rust_mut().alarms.add(hour, minute, label.to_string(), repeat_daily);
        self.as_mut().set_systemd_alarms_enabled(systemd_supported() && result.is_ok());
        let (json, message) = {
            let rust = self.as_mut().rust_mut();
            (
                serde_json::to_string(rust.alarms.alarms()).unwrap_or_else(|_| "[]".to_owned()),
                result.err(),
            )
        };
        self.as_mut().set_alarms_json(QString::from(json));
        match message {
            Some(error) => self.set_status_message(QString::from(error)),
            None => self.set_status_message(QString::from("Alarm saved and scheduled.")),
        }
    }

    pub fn toggle_alarm(mut self: Pin<&mut Self>, index: i32, enabled: bool) {
        let result = if index < 0 {
            Err("Invalid alarm entry.".to_owned())
        } else {
            self.as_mut().rust_mut().alarms.toggle(index as usize, enabled)
        };
        self.as_mut().set_systemd_alarms_enabled(systemd_supported() && result.is_ok());
        self.as_mut().refresh_alarms();
        match result {
            Ok(()) => self.set_status_message(QString::from("Alarm updated.")),
            Err(error) => self.set_status_message(QString::from(error)),
        }
    }

    pub fn remove_alarm(mut self: Pin<&mut Self>, index: i32) {
        let result = if index < 0 {
            Err("Invalid alarm entry.".to_owned())
        } else {
            self.as_mut().rust_mut().alarms.remove(index as usize)
        };
        self.as_mut().set_systemd_alarms_enabled(systemd_supported() && result.is_ok());
        self.as_mut().refresh_alarms();
        match result {
            Ok(()) => self.set_status_message(QString::from("Alarm deleted.")),
            Err(error) => self.set_status_message(QString::from(error)),
        }
    }

    pub fn check_alarms(mut self: Pin<&mut Self>) {
        let due = self.as_mut().rust_mut().alarms.fire(Local::now(), None);
        if !due.is_empty() {
            self.as_mut().refresh_alarms();
            let text = due.join(", ");
            let event = *self.alarm_event() + 1;
            self.as_mut().set_alarm_event_text(QString::from(format!("Time for: {text}")));
            self.as_mut().set_alarm_event(event);
            self.set_status_message(QString::from("An alarm is due."));
        }
    }

    fn refresh_stopwatch(mut self: Pin<&mut Self>) {
        let (display, running) = {
            let stopwatch = &self.as_mut().rust_mut().stopwatch;
            (stopwatch.display(), stopwatch.is_running())
        };
        self.as_mut().set_stopwatch_display(QString::from(display));
        self.set_stopwatch_running(running);
    }

    fn refresh_alarms(mut self: Pin<&mut Self>) {
        let json = {
            let rust = self.as_mut().rust_mut();
            serde_json::to_string(rust.alarms.alarms()).unwrap_or_else(|_| "[]".to_owned())
        };
        self.set_alarms_json(QString::from(json));
    }

    fn refresh_timers(mut self: Pin<&mut Self>) {
        let json = {
            let rust = self.as_mut().rust_mut();
            timers_state_json(&rust.timers)
        };
        self.set_timers_json(QString::from(json));
    }
}
