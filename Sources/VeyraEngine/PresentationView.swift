// SPDX-License-Identifier: GPL-3.0-only
// CAMetalLayer-backed view driven by a CADisplayLink on its own thread, so
// output pacing never waits for SwiftUI/main-thread work.
//
// Just-in-time rendering: the display link fires right after a vsync, a whole
// refresh before the picture it asks for is visible. Deciding that early means
// every picture or motion field that becomes ready during that refresh waits
// for the next one, so the planner has to add a full refresh of latency. The
// output view instead sleeps until `renderBudget` before the deadline, then
// plans and renders. The budget adapts: it starts at a full refresh (old
// behaviour), learns how late presentation normally lands, then shrinks slowly
// and backs off at once when a picture misses its refresh.
import AppKit
import Darwin
import Metal
import QuartzCore
import VeyraCore

public final class PresentationView: NSView {
    public enum Mode { case output, input }

    public let mode: Mode
    public weak var engine: Engine?
    private var metalLayer: CAMetalLayer { layer as! CAMetalLayer }
    private var link: CADisplayLink?
    private var renderThread: Thread?
    private let inputDivider = 2        // input preview at half the refresh rate is plenty

    public var vsync = true { didSet { metalLayer.displaySyncEnabled = vsync } }
    /// Render as late as possible before each refresh (output view only).
    public var justInTime = true
    private let pacer = FramePacer()
    /// Seconds before the vsync at which rendering currently starts.
    public var renderBudget: Double { pacer.budget.snapshot }

    public init(engine: Engine, mode: Mode) {
        self.engine = engine
        self.mode = mode
        super.init(frame: .zero)
        wantsLayer = true
        layerContentsRedrawPolicy = .never
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    public override func makeBackingLayer() -> CALayer {
        let l = CAMetalLayer()
        l.device = engine?.ctx.device
        l.pixelFormat = .bgra8Unorm
        l.framebufferOnly = true
        l.maximumDrawableCount = 3
        l.allowsNextDrawableTimeout = true
        l.displaySyncEnabled = true
        l.backgroundColor = NSColor.black.cgColor
        l.isOpaque = true            // eligible for direct scan-out in full screen (skips compositing)
        return l
    }

    public override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        stopLink()
        guard window != nil else { return }
        pacer.reset()
        let link = displayLink(target: self, selector: #selector(tick(_:)))
        self.link = link
        let t = Thread { [weak self] in
            guard let self, let link = self.link else { return }
            link.add(to: .current, forMode: .common)
            while !Thread.current.isCancelled { RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.25)) }
        }
        t.name = mode == .output ? "veyra.present.output" : "veyra.present.input"
        t.qualityOfService = .userInteractive
        t.start()
        renderThread = t
    }

    private func stopLink() {
        link?.invalidate()
        link = nil
        renderThread?.cancel()
        renderThread = nil
    }

    public override func layout() {
        super.layout()
        let scale = window?.backingScaleFactor ?? 2
        metalLayer.contentsScale = scale
        metalLayer.drawableSize = CGSize(width: max(1, bounds.width * scale), height: max(1, bounds.height * scale))
    }

    private var tickCount = 0
    private var tracedFrames = 0

    @objc private func tick(_ link: CADisplayLink) {
        // The display's refresh period. (targetTimestamp - timestamp stretches
        // to two refreshes when this tick fired late, which made the pacer
        // throw away its calibration on every hitch.)
        let interval = max(1.0 / 240, link.duration > 0 ? link.duration : link.targetTimestamp - link.timestamp)
        let target = link.targetTimestamp
        let paced = mode == .output && justInTime && vsync
        if paced {
            FramePacer.sleep(until: target - pacer.budget(interval: interval))
            tracedFrames += 1
            if tracedFrames % 300 == 0 {          // every ~5 s at 60 Hz, for field logs
                FileHandle.standardError.write(String(format: "present: just-in-time budget %.1f ms, missed refreshes %llu (not shown %llu), offset %.1f ms (normal %.1f), backlog drained %llu\n",
                                                      pacer.budget.snapshot * 1000, pacer.misses.snapshot, pacer.notShown,
                                                      pacer.lastOffset * 1000, pacer.normalOffset * 1000, pacer.drained.snapshot).data(using: .utf8)!)
            }
        }
        // Drain a drawable backlog: every hitch leaves one more picture queued,
        // and rendering one per refresh never shrinks the queue, so latency
        // stays a refresh (or several) higher for the rest of the session.
        // Skipping one render lets the queue catch up; the display still shows
        // a queued picture this refresh.
        if paced && pacer.takeDrainSkip() { return }
        let started = CACurrentMediaTime()
        guard let engine, let cb = engine.ctx.presentQueue.makeCommandBuffer() else { return }
        var texture: MTLTexture?
        switch mode {
        case .output:
            texture = engine.renderOutput(tick: link.targetTimestamp, displayInterval: interval, into: cb)
        case .input:
            tickCount += 1
            if tickCount % inputDivider == 0 { texture = engine.latestInputTexture }
        }
        guard let tex = texture else { cb.commit(); return }
        guard let drawable = metalLayer.nextDrawable() else { cb.commit(); return }
        let final: MTLCommandBuffer
        if mode == .output {
            final = engine.encodePresentation(cb, texture: tex, to: drawable)   // may run AI upscaling
        } else {
            engine.encodeBlit(cb, texture: tex, to: drawable)
            final = cb
        }
        if paced {
            let pacer = self.pacer
            final.addCompletedHandler { _ in pacer.rendered(seconds: CACurrentMediaTime() - started) }
            drawable.addPresentedHandler { d in pacer.presented(at: d.presentedTime, target: target, interval: interval) }
        }
        final.present(drawable)
        final.commit()
    }

    deinit { stopLink() }
}

/// Adapts how long before each vsync rendering starts (see the file header).
final class FramePacer: @unchecked Sendable {
    let budget = Locked<Double>(1.0 / 60)
    let misses = Locked<UInt64>(0)
    /// Renders skipped to drain a queued backlog.
    let drained = Locked<UInt64>(0)
    private var backlogRun = 0
    private var drainPending = false
    private(set) var notShown: UInt64 = 0
    private(set) var lastOffset = 0.0
    private(set) var normalOffset = 0.0
    private let lock = NSLock()
    private var renderTimes = RollingStats(capacity: 120)   // wake -> GPU done
    private var offsets = RollingStats(capacity: 240)       // presentedTime - target at full budget
    private var calibrated = 0
    private var droppedRun = 0
    private var good = 0
    private var holdUntil = 0.0
    private var current = 1.0 / 60
    private var interval = 1.0 / 60

    static let minimum = 0.003

    func reset() {
        lock.lock(); defer { lock.unlock() }
        renderTimes.reset(); offsets.reset()
        calibrated = 0; good = 0; holdUntil = 0; droppedRun = 0
        current = interval
        budget.write { $0 = current }
    }

    func budget(interval i: Double) -> Double {
        lock.lock(); defer { lock.unlock() }
        if abs(i - interval) > 0.0015 {             // refresh rate changed: recalibrate
            interval = i
            calibrated = 0; offsets.reset(); good = 0
            current = i
        }
        return min(current, i)
    }

    /// True once when pictures have kept landing a refresh or more late.
    func takeDrainSkip() -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard drainPending else { return false }
        drainPending = false
        backlogRun = 0
        drained.write { $0 += 1 }
        return true
    }

    func rendered(seconds: Double) {
        lock.lock(); defer { lock.unlock() }
        renderTimes.add(seconds)
    }

    func presented(at presented: Double, target: Double, interval i: Double) {
        lock.lock(); defer { lock.unlock() }
        let now = CACurrentMediaTime()
        // Calibrate at full budget: where does a picture normally land
        // (direct scan-out ~0, composited windows later)?
        if calibrated < 90 {
            if presented > 0 { offsets.add(presented - target); calibrated += 1 }
            return
        }
        let normal = offsets.isEmpty ? 0 : offsets.percentile(0.1)
        normalOffset = normal
        // Never shown: either replaced by the next picture in the same refresh
        // (this one was late) or the window is hidden/covered (every picture is
        // dropped). Judge once a picture is shown again: a short run of drops
        // is a miss, a long run is a hidden window and says nothing about pacing.
        if presented <= 0 {
            notShown += 1
            droppedRun += 1
            return
        }
        lastOffset = presented - target
        // Queued backlog: several pictures in a row a refresh+ behind normal.
        if presented - target > normal + i * 0.75 { backlogRun += 1 } else { backlogRun = 0 }
        if backlogRun >= 4 && !drainPending { drainPending = true }
        let dropped = droppedRun > 0 && droppedRun < 10
        droppedRun = 0
        let missed = dropped || presented - target > normal + i * 0.5
        if missed {
            misses.write { $0 += 1 }
            current = min(i, current + 0.002)
            holdUntil = now + 10                    // do not creep back to the edge for a while
            good = 0
        } else {
            good += 1
            let floor = max(FramePacer.minimum, (renderTimes.isEmpty ? 0.004 : renderTimes.percentile(0.98)) + 0.0025)
            if good >= 30 && now > holdUntil && current > floor {
                current = max(floor, current - 0.0005)
                good = 0
            }
            if current < floor { current = floor }
        }
        budget.write { $0 = current }
    }

    /// Precise sleep on the render thread (timer slack would eat the budget).
    static func sleep(until t: Double) {
        let now = CACurrentMediaTime()
        guard t > now + 0.0002 else { return }
        var tb = mach_timebase_info_data_t()
        mach_timebase_info(&tb)
        let ticks = UInt64((t - now) * 1e9 * Double(tb.denom) / Double(tb.numer))
        mach_wait_until(mach_absolute_time() + ticks)
    }
}
