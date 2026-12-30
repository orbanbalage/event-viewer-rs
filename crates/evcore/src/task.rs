//! Attach Task To This Event: a Task Scheduler task that starts a program whenever an event is logged.

use crate::filter::{Filter, Names, xml_escape};

/// The Task Scheduler folder the tasks go in, the same one the built-in viewer uses.
pub const TASK_FOLDER: &str = "Event Viewer Tasks";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventTask {
    pub name: String,
    pub description: String,
    /// The event that starts the task.
    pub channel: String,
    pub provider: String,
    pub event_id: u32,
    pub program: String,
    pub arguments: String,
    /// Folder to start in; may be empty.
    pub directory: String,
}

impl EventTask {
    /// A problem to show the user, if the task can't be created as typed.
    pub fn problem(&self) -> Option<&'static str> {
        if self.name.trim().is_empty() {
            return Some("Type a name for the task.");
        }
        // Task Scheduler stores tasks as files.
        if self
            .name
            .contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        {
            return Some("A task name can't contain any of these: \\ / : * ? \" < > |");
        }
        if self.program.trim().is_empty() {
            return Some("Choose the program to start.");
        }
        None
    }

    /// The query whose events start the task.
    fn subscription(&self) -> String {
        let filter = Filter {
            sources: vec![self.provider.clone()],
            event_ids: self.event_id.to_string(),
            ..Default::default()
        };
        filter.query_list(std::slice::from_ref(&self.channel), &Names::default())
    }

    /// The task as Task Scheduler XML. It runs as the current user, while signed in, without administrator rights.
    pub fn to_xml(&self) -> String {
        let optional = |tag: &str, value: &str| {
            if value.trim().is_empty() {
                String::new()
            } else {
                format!("      <{tag}>{}</{tag}>\r\n", xml_escape(value.trim()))
            }
        };
        format!(
            "<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n  \
             <RegistrationInfo>\r\n    <Description>{}</Description>\r\n  </RegistrationInfo>\r\n  \
             <Triggers>\r\n    <EventTrigger>\r\n      <Enabled>true</Enabled>\r\n      \
             <Subscription>{}</Subscription>\r\n    </EventTrigger>\r\n  </Triggers>\r\n  \
             <Principals>\r\n    <Principal id=\"Author\">\r\n      <LogonType>InteractiveToken</LogonType>\r\n      \
             <RunLevel>LeastPrivilege</RunLevel>\r\n    </Principal>\r\n  </Principals>\r\n  \
             <Settings>\r\n    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\r\n    \
             <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\r\n  </Settings>\r\n  \
             <Actions Context=\"Author\">\r\n    <Exec>\r\n{}{}{}    </Exec>\r\n  </Actions>\r\n</Task>\r\n",
            xml_escape(self.description.trim()),
            xml_escape(&self.subscription()),
            optional("Command", self.program.trim().trim_matches('"')),
            optional("Arguments", &self.arguments),
            optional("WorkingDirectory", self.directory.trim().trim_matches('"')),
        )
    }
}

/// Creates the task. Fails if one with this name is already there. Call from a worker thread.
#[cfg(windows)]
pub fn create(task: &EventTask) -> crate::Result<()> {
    use crate::Error;
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, WIN32_ERROR};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows::Win32::System::TaskScheduler::{
        ITaskFolder, ITaskService, TASK_CREATE, TASK_LOGON_INTERACTIVE_TOKEN, TaskScheduler,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::core::BSTR;

    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            // SAFETY: balances the successful CoInitializeEx on this thread; every interface was dropped before.
            unsafe { CoUninitialize() }
        }
    }

    let error = |e: windows::core::Error| {
        let code = WIN32_ERROR::from_error(&e).map_or(e.code().0 as u32, |w| w.0);
        if code == ERROR_ALREADY_EXISTS.0 {
            Error::new(format!(
                "There is already a task named \"{}\". Choose another name.",
                task.name.trim()
            ))
        } else {
            Error::win32(code, "Creating the task")
        }
    };
    let none = VARIANT::default();
    // SAFETY: COM is initialised on this thread first and `_com` is dropped after every interface declared below
    // it. All arguments are owned strings and variants that outlive their calls.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(error)?;
        let _com = Com;
        let service: ITaskService =
            CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER).map_err(error)?;
        service.Connect(&none, &none, &none, &none).map_err(error)?;
        let folder: ITaskFolder = match service.GetFolder(&BSTR::from(format!("\\{TASK_FOLDER}"))) {
            Ok(f) => f,
            Err(_) => service
                .GetFolder(&BSTR::from("\\"))
                .and_then(|root| root.CreateFolder(&BSTR::from(TASK_FOLDER), &none))
                .map_err(error)?,
        };
        folder
            .RegisterTask(
                &BSTR::from(task.name.trim()),
                &BSTR::from(task.to_xml()),
                TASK_CREATE.0,
                &none,
                &none,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &none,
            )
            .map_err(error)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eventxml::{parse, unescape};

    fn task() -> EventTask {
        EventTask {
            name: "System_disk_7".into(),
            description: "Bad <block>".into(),
            channel: "System".into(),
            provider: "disk".into(),
            event_id: 7,
            program: "\"C:\\Program Files\\a & b.exe\"".into(),
            arguments: "/x \"1\"".into(),
            directory: String::new(),
        }
    }

    #[test]
    fn xml_carries_the_trigger_and_the_program() {
        let xml = task().to_xml();
        let root = parse(&xml).expect("well-formed");
        let exec = root.child("Actions").unwrap().child("Exec").unwrap();
        assert_eq!(
            exec.child("Command").unwrap().text,
            "C:\\Program Files\\a & b.exe"
        );
        assert_eq!(exec.child("Arguments").unwrap().text, "/x \"1\"");
        assert!(exec.child("WorkingDirectory").is_none());
        let start = xml.find("<Subscription>").unwrap() + "<Subscription>".len();
        let end = xml.find("</Subscription>").unwrap();
        let query = unescape(&xml[start..end]);
        assert!(query.contains("<Select Path=\"System\">"), "{query}");
        assert!(query.contains("Provider[@Name='disk']"), "{query}");
        assert!(query.contains("EventID=7"), "{query}");
    }

    #[test]
    fn names_and_programs_are_checked() {
        assert_eq!(task().problem(), None);
        let bad = |f: fn(&mut EventTask)| {
            let mut t = task();
            f(&mut t);
            t.problem().is_some()
        };
        assert!(bad(|t| t.name = " ".into()));
        assert!(bad(|t| t.name = "a/b".into()));
        assert!(bad(|t| t.program = String::new()));
    }
}
