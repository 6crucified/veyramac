// SPDX-License-Identifier: GPL-3.0-only
//! AI super resolution pipelined `DEPTH` refreshes deep.
//!
//! Done synchronously, each refresh pays split (GPU) + model (Neural Engine) +
//! merge (GPU) in a row; with frame generation also using the GPU that takes
//! 18-30 ms on an M3, more than a 16.7 ms refresh. Pipelined, refresh N shows
//! the picture taken `depth` refreshes earlier: one command buffer merges that
//! picture's model output and splits the current one, and the model runs on
//! the Neural Engine while the GPU is free for other work.

use std::sync::{Arc, Mutex};

use objc2::rc::Retained;
use pixel_core::RollingStats;
use pixel_gpu::neural::AiSuperResolution;
use pixel_gpu::{CommandBuffer, GpuError, MetalContext, Texture, on_completed};
use pixel_input::host_now;

/// Depth the engine uses. 1 missed ~30 % of refreshes on an M3 with frame
/// generation running (the model alone takes 9-21 ms then); 2 missed 0-3 %.
pub const DEPTH: usize = 2;

pub enum Step {
    /// AI picture of the input taken `depth` refreshes ago: show it.
    Upscaled(Retained<Texture>),
    /// The model has not finished that picture: show this again. The input was not taken.
    Late(Retained<Texture>),
    /// Nothing upscaled yet: show the input itself, scaled normally.
    WarmingUp,
}

#[derive(Default)]
struct LaneState {
    /// Split or model in flight.
    busy: bool,
    /// Model output waiting to be merged.
    ready: bool,
    generation: u64,
    failure: Option<GpuError>,
}

/// One scaler with its own sessions and buffers; lanes run concurrently.
struct Lane {
    sr: Mutex<AiSuperResolution>,
    state: Mutex<LaneState>,
}

pub struct PipelinedUpscaler {
    lanes: Vec<Arc<Lane>>,
    cursor: usize,
    outputs: Vec<Retained<Texture>>,
    output_index: usize,
    last_shown: Option<Retained<Texture>>,
    pub input_width: usize,
    pub input_height: usize,
    pub output_width: usize,
    pub output_height: usize,
    /// Model time per picture, ms.
    pub model_ms: Arc<Mutex<RollingStats>>,
    /// Called with the host time each model run finished (perf test).
    pub on_model_done: Option<Arc<dyn Fn(f64) + Send + Sync>>,
}

unsafe impl Send for PipelinedUpscaler {}

impl PipelinedUpscaler {
    pub fn new(ctx: Arc<MetalContext>, width: usize, height: usize, depth: usize) -> Result<Self, GpuError> {
        let lanes = (0..depth.max(1))
            .map(|_| {
                Ok(Arc::new(Lane {
                    sr: Mutex::new(AiSuperResolution::new(ctx.clone(), width, height)?),
                    state: Mutex::new(LaneState::default()),
                }))
            })
            .collect::<Result<Vec<_>, GpuError>>()?;
        let (ow, oh, outputs) = {
            let sr = lanes[0].sr.lock().unwrap();
            let outs = (0..2).map(|_| sr.make_output_texture(&ctx, "sr.pipelined")).collect::<Result<Vec<_>, _>>()?;
            (sr.output_width(), sr.output_height(), outs)
        };
        Ok(Self {
            lanes,
            cursor: 0,
            outputs,
            output_index: 0,
            last_shown: None,
            input_width: width,
            input_height: height,
            output_width: ow,
            output_height: oh,
            model_ms: Arc::new(Mutex::new(RollingStats::new(120))),
            on_model_done: None,
        })
    }

    /// Refreshes between taking a picture and showing it upscaled.
    pub fn depth(&self) -> usize {
        self.lanes.len()
    }

    /// Forget pictures in flight. Model runs still going finish but are not shown.
    pub fn reset(&mut self) {
        for l in &self.lanes {
            let mut s = l.state.lock().unwrap();
            s.generation += 1;
            s.ready = false;
        }
        self.last_shown = None;
    }

    /// Encodes this refresh's work into `cb`: the merge of the picture taken
    /// `depth` refreshes ago (when ready), then the split of `picture`. Its
    /// model starts when `cb` completes. Call once per refresh, from one thread.
    pub fn encode(&mut self, cb: &CommandBuffer, picture: &Texture) -> Result<Step, GpuError> {
        let lane = self.lanes[self.cursor].clone();
        let (busy, ready, generation) = {
            let mut s = lane.state.lock().unwrap();
            if let Some(e) = s.failure.take() {
                s.busy = false;
                return Err(e);
            }
            (s.busy, s.ready, s.generation)
        };
        if busy {
            return Ok(match &self.last_shown {
                Some(t) => Step::Late(t.clone()),
                None => Step::WarmingUp, // after a reset with a run still going
            });
        }
        let mut step = Step::WarmingUp;
        {
            let sr = lane.sr.lock().unwrap();
            if ready {
                self.output_index = (self.output_index + 1) % self.outputs.len();
                let out = self.outputs[self.output_index].clone();
                sr.encode_merge(cb, &out)?;
                self.last_shown = Some(out.clone());
                step = Step::Upscaled(out);
            }
            sr.encode_split(cb, picture)?;
        }
        self.cursor = (self.cursor + 1) % self.lanes.len();
        {
            let mut s = lane.state.lock().unwrap();
            s.busy = true;
            s.ready = false;
        }
        let (model_ms, done) = (self.model_ms.clone(), self.on_model_done.clone());
        on_completed(cb, move |cb| {
            if let Some(e) = objc2_metal::MTLCommandBuffer::error(cb) {
                let mut s = lane.state.lock().unwrap();
                s.busy = false;
                s.failure = Some(GpuError::CommandBuffer(e.localizedDescription().to_string()));
                return;
            }
            let lane2 = lane.clone();
            let (model_ms, done) = (model_ms.clone(), done.clone());
            lane.sr.lock().unwrap().start_model(move |result| {
                let now = host_now();
                {
                    let mut s = lane2.state.lock().unwrap();
                    s.busy = false;
                    match &result {
                        Ok(_) => s.ready = s.generation == generation,
                        Err(e) => s.failure = Some(e.clone()),
                    }
                }
                if let Ok(seconds) = result {
                    model_ms.lock().unwrap().add(seconds * 1000.0);
                    if let Some(d) = &done {
                        d(now);
                    }
                }
            });
        });
        Ok(step)
    }
}
