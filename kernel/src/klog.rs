use alloc::collections::VecDeque;
use alloc::string::String;
use spin::Mutex;

const MAX_LOG_LINES: usize = 256;

static RING_LOG: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static CURRENT_LINE: Mutex<String> = Mutex::new(String::new());

pub fn push_str(s: &str) {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let mut cur = CURRENT_LINE.lock();
        for ch in s.chars() {
            if ch == '\n' {
                let mut ring = RING_LOG.lock();
                if ring.len() >= MAX_LOG_LINES {
                    ring.pop_front();
                }
                ring.push_back(core::mem::take(&mut *cur));
            } else if ch != '\x08' {
                cur.push(ch);
            }
        }
    });
}

pub fn snapshot_lines() -> alloc::vec::Vec<String> {
    x86_64::instructions::interrupts::without_interrupts(|| {
        RING_LOG.lock().iter().cloned().collect()
    })
}
