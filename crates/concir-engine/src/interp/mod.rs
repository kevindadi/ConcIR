mod canonical;
mod exec_ctrl;
mod exec_sync;
mod predicates;
pub mod state;

pub use state::MachineState;

use concir_sem::monitor::MonitorConfig;
use concir_sem::outcome::{
    AnalysisBounds, BackendResult,
};
use concir_sem::program::SemProgram;
use concir_sem::system::{
    BlockedRecord, Enabled, Predicate, TransitionSystem,
};

use state::ThreadStatus;


pub struct Interpreter<'a> {
    pub program: &'a SemProgram,
    pub bounds: AnalysisBounds,
    pub monitor: MonitorConfig,
}

impl<'a> Interpreter<'a> {
    pub fn new(program: &'a SemProgram, bounds: AnalysisBounds) -> Self {
        Interpreter {
            program,
            bounds,
            monitor: MonitorConfig::unbounded(),
        }
    }

    pub fn with_monitor(
        program: &'a SemProgram,
        bounds: AnalysisBounds,
        monitor: MonitorConfig,
    ) -> Self {
        Interpreter {
            program,
            bounds,
            monitor,
        }
    }


}

impl<'a> TransitionSystem for Interpreter<'a> {
    type State = MachineState;

    fn program(&self) -> &SemProgram {
        self.program
    }

    fn initial(&self) -> BackendResult<MachineState> {
        let mut state = MachineState::initial(self.program)?;
        // Drop the transparent-entry completion if the contract does not
        // observe it.
        let entry = self.program.entry();
        if self.monitor.max_for(entry) == 0 {
            state.completed_functions.remove(&entry);
        }
        Ok(state)
    }

    fn successors(&self, state: &MachineState) -> BackendResult<Enabled<MachineState>> {
        let mut enabled = Enabled::empty();
        for tid in state.threads.keys().copied().collect::<Vec<_>>() {
            match &state.threads[&tid].status {
                ThreadStatus::Runnable => {
                    for step in self.step_thread(state, tid, &mut enabled.boundary)? {
                        enabled.steps.push(step);
                    }
                }
                ThreadStatus::Blocked(reason) => {
                    for step in self.resume_thread(state, tid, reason)? {
                        enabled.steps.push(step);
                    }
                }
                ThreadStatus::Finished => {}
            }
        }
        Ok(enabled)
    }

    fn is_finished(&self, state: &MachineState) -> bool {
        state
            .threads
            .values()
            .all(|t| t.status == ThreadStatus::Finished)
    }

    fn blocked(&self, state: &MachineState) -> Vec<BlockedRecord> {
        self.blocked_impl(state)
    }
    fn instances(&self, state: &MachineState) -> Vec<concir_sem::system::InstanceState> {
        self.instances_impl(state)
    }
    fn doom_snapshot(&self, state: &MachineState) -> concir_sem::system::DoomState {
        self.doom_snapshot_impl(state)
    }
    fn satisfied(&self, state: &MachineState, predicate: &Predicate) -> bool {
        self.satisfied_impl(state, predicate)
    }
    fn active_invocations(
        &self,
        state: &MachineState,
        func: concir_sem::ids::FunctionId,
    ) -> Vec<(concir_sem::ids::ThreadId, concir_sem::ids::FrameId)> {
        self.active_invocations_impl(state, func)
    }
    fn invocation_satisfies(
        &self,
        state: &MachineState,
        thread: concir_sem::ids::ThreadId,
        frame: concir_sem::ids::FrameId,
        target_func: concir_sem::ids::FunctionId,
        predicate: &Predicate,
    ) -> bool {
        self.invocation_satisfies_impl(state, thread, frame, target_func, predicate)
    }
    fn channel_buffer(
        &self,
        state: &MachineState,
        channel: concir_sem::ids::ResourceId,
    ) -> Vec<concir_sem::value::Value> {
        self.channel_buffer_impl(state, channel)
    }
    fn pending_send_value(
        &self,
        state: &MachineState,
        thread: concir_sem::ids::ThreadId,
        channel: concir_sem::ids::ResourceId,
    ) -> Option<concir_sem::value::Value> {
        self.pending_send_value_impl(state, thread, channel)
    }
    fn eval_channel_send_expr(
        &self,
        state: &MachineState,
        thread: concir_sem::ids::ThreadId,
        func: concir_sem::ids::FunctionId,
        pc: usize,
    ) -> Option<concir_sem::value::Value> {
        self.eval_channel_send_expr_impl(state, thread, func, pc)
    }
    fn read_recv_dst_value(
        &self,
        state: &MachineState,
        thread: concir_sem::ids::ThreadId,
        func: concir_sem::ids::FunctionId,
        pc: usize,
    ) -> Option<Option<concir_sem::value::Value>> {
        self.read_recv_dst_value_impl(state, thread, func, pc)
    }
    fn canonical(&self, state: &MachineState) -> String {
        canonical::render_state(self.program, state, &|v| v.canonical())
    }
    fn state_key(&self, state: &MachineState) -> String {
        canonical::render_state(self.program, state, &|v| v.key())
    }
}
