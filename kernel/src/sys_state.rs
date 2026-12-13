use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

#[derive(Debug, Clone)]
pub struct ProcessEntry {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub nice: i8,
    pub state: &'static str,
    pub name: String,
    pub exec_path: String,
    pub nohup: bool,
    pub start_tick: u64,
    pub cycles: u64,
    pub mem_kib: usize,
}

#[derive(Debug, Clone)]
pub struct MountEntry {
    pub device: String,
    pub mountpoint: String,
    pub fstype: String,
    pub options: String,
}

pub struct RuntimeState {
    pub initialized: bool,
    pub next_pid: u32,
    pub procs: Vec<ProcessEntry>,
    pub mounts: Vec<MountEntry>,
}

impl RuntimeState {
    pub const fn new_uninit() -> Self {
        Self {
            initialized: false,
            next_pid: 10,
            procs: Vec::new(),
            mounts: Vec::new(),
        }
    }

    pub fn ensure_init(&mut self) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        self.next_pid = 10;

        self.procs.push(ProcessEntry {
            pid: 0,
            ppid: 0,
            uid: 0,
            nice: -20,
            state: "RUN",
            name: String::from("[kernel]"),
            exec_path: String::from("/boot/legacyos-kernel"),
            nohup: true,
            start_tick: 0,
            cycles: 0,
            mem_kib: 4096,
        });
        self.procs.push(ProcessEntry {
            pid: 1,
            ppid: 0,
            uid: 0,
            nice: 0,
            state: "RUN",
            name: String::from("/bin/init.ex"),
            exec_path: String::from("/bin/init.ex"),
            nohup: true,
            start_tick: 1,
            cycles: 0,
            mem_kib: 64,
        });
        self.procs.push(ProcessEntry {
            pid: 2,
            ppid: 1,
            uid: 0,
            nice: 0,
            state: "RUN",
            name: String::from("legacy-ksh (vt0)"),
            exec_path: String::from("/boot/legacyos-kernel"),
            nohup: true,
            start_tick: 2,
            cycles: 0,
            mem_kib: 256,
        });

        self.mounts.push(MountEntry {
            device: String::from("ram0"),
            mountpoint: String::from("/"),
            fstype: String::from("legacyfs"),
            options: String::from("rw,noatime,lgfs"),
        });
        self.mounts.push(MountEntry {
            device: String::from("devfs"),
            mountpoint: String::from("/dev"),
            fstype: String::from("devfs"),
            options: String::from("rw"),
        });
        self.mounts.push(MountEntry {
            device: String::from("procfs"),
            mountpoint: String::from("/proc"),
            fstype: String::from("procfs"),
            options: String::from("rw"),
        });
    }

    pub fn spawn_job(
        &mut self,
        uid: u32,
        nice: i8,
        state: &'static str,
        name: String,
        exec_path: String,
        nohup: bool,
        tick: u64,
        cycles: u64,
        mem_kib: usize,
    ) -> u32 {
        self.ensure_init();
        let pid = self.next_pid;
        self.next_pid += 1;
        self.procs.push(ProcessEntry {
            pid,
            ppid: 2,
            uid,
            nice,
            state,
            name,
            exec_path,
            nohup,
            start_tick: tick,
            cycles,
            mem_kib,
        });
        pid
    }

    pub fn kill_pid(&mut self, pid: u32) -> Result<ProcessEntry, &'static str> {
        self.ensure_init();
        if pid <= 2 {
            return Err("cannot terminate core kernel/init/console task");
        }
        let Some(pos) = self.procs.iter().position(|p| p.pid == pid) else {
            return Err("no such PID");
        };
        Ok(self.procs.remove(pos))
    }

    pub fn remove_by_exec_path(&mut self, exec_path: &str) -> usize {
        self.ensure_init();
        let before = self.procs.len();
        self.procs.retain(|p| p.pid <= 2 || p.exec_path != exec_path);
        before - self.procs.len()
    }
}

pub static SYS_STATE: Mutex<RuntimeState> = Mutex::new(RuntimeState::new_uninit());
