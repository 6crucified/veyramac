// SPDX-License-Identifier: GPL-3.0-only
// PlayStation 5 Remote Play input backend.
//
// Protocol, pairing and session: chiaki-ng (via CChiakiBridge). Decoding:
// VideoToolbox (H26xDecoder). Pairing uses the console's own Link Device PIN
// and the user's PSN account id; nothing bypasses Sony's authentication.
//
// A Remote Play stream is not a capture feed: pictures arrive over Wi-Fi or
// Ethernet with jitter and loss, already compressed. The stream's nominal
// cadence (30 or 60 fps as negotiated) is reconstructed from arrival times
// with a sliding-minimum de-jitter clock, lost frames advance the clock, and
// network/decode statistics are reported separately from interpolation.
import CChiakiBridge
import CoreMedia
import Foundation
import GameController
import VeyraCore

public struct RemotePlaySettings: Sendable, Equatable, Codable {
    public enum Resolution: Int, Sendable, CaseIterable, Codable { case p720 = 720, p1080 = 1080 }
    public var resolution: Resolution = .p1080
    /// 30 is recommended with frame generation: a 30 fps game streamed at 60
    /// wastes half the bitrate on repeated pictures; at 30 every bit goes to
    /// real pictures (cleaner, fewer damaged frames) and Veyra generates 60.
    public var fps: Int = 30
    /// 0 = automatic: chosen from how the Mac reaches the console (NetworkAdvisor).
    public var bitrateKbps: Int = 0
    public var codec: VideoCodec = .hevc
    public var playAudio = true
    public var forwardGamepad = true
    /// DualSense mode: the console sends adaptive trigger effects and haptics,
    /// played on the local controller (ControllerFeedback).
    public var controllerFeedback = true
    /// With a capture card, also open a Remote Play link (controls only) to the
    /// paired console: keyboard, mouse, on-screen controller and haptics work
    /// while picture and sound come from the capture card.
    public var captureControls = true
    public init() {}

    enum CodingKeys: String, CodingKey { case resolution, fps, bitrateKbps, codec, playAudio, forwardGamepad, controllerFeedback, captureControls }

    /// Missing keys (settings saved by an older build) keep their defaults.
    public init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        func v<T: Decodable>(_ k: CodingKeys, _ def: T) -> T { (try? c.decodeIfPresent(T.self, forKey: k)) ?? def }
        let x = RemotePlaySettings()
        resolution = v(.resolution, x.resolution)
        fps = v(.fps, x.fps)
        bitrateKbps = v(.bitrateKbps, x.bitrateKbps)
        codec = v(.codec, x.codec)
        playAudio = v(.playAudio, x.playAudio)
        forwardGamepad = v(.forwardGamepad, x.forwardGamepad)
        controllerFeedback = v(.controllerFeedback, x.controllerFeedback)
        captureControls = v(.captureControls, x.captureControls)
    }

    var size: (Int, Int) { resolution == .p1080 ? (1920, 1080) : (1280, 720) }
}

public final class RemotePlayProvider: VideoInputProvider, @unchecked Sendable {
    public let kind = SourceKind.remotePlay
    public weak var sink: (any VideoFrameSink)?
    public var settings = RemotePlaySettings()
    /// Input link only (capture card mode): no video or audio is requested or
    /// shown, and the provider's state is not reported to the sink, which is
    /// following the capture card. Set before `start`.
    public var controlsOnly = false
    /// Called when the console asks for its login passcode; return nil to cancel.
    public var loginPinHandler: (@Sendable (_ incorrect: Bool) async -> String?)?
    public let audio = RemotePlayAudio()
    /// How the Mac reached the console for the current session.
    public private(set) var networkReport: NetworkReport?

    public static var backendAvailable: Bool { vrp_available() }
    public static var backendVersion: String { String(cString: vrp_backend_version()) }

    private let state_ = Locked<ProviderState>(.idle)
    private let format_ = Locked<VideoFormat?>(nil)
    private let diag = Locked(SourceDiagnostics())
    public var state: ProviderState { state_.snapshot }
    public var format: VideoFormat? { format_.snapshot }
    public var diagnostics: SourceDiagnostics { diag.snapshot }

    // userInteractive: controller input hops through this queue on its way to the console.
    private let control = DispatchQueue(label: "veyra.remoteplay.control", qos: .userInteractive)
    private var session: OpaquePointer?
    private var box: Unmanaged<CallbackBox>?
    private var decoder: H26xDecoder?
    private var console: PairedConsole?
    private var host = ""
    private var userStopped = false
    private var reconnects = 0
    private var statsTimer: DispatchSourceTimer?
    private var gamepad: GamepadForwarder?
    private var feedback: ControllerFeedback?

    // de-jitter clock (decoder output thread only)
    private var clock = StreamClock(period: 1.0 / 30)
    private var frameIndex: Int64 = 0      // presentation index (diagnostics / PTS)
    private var sequence: UInt64 = 0
    private var jitter = RollingStats(capacity: 120)
    private var decodeMs = RollingStats(capacity: 120)
    private var lastPackets: (UInt64, UInt64) = (0, 0)
    private var pendingLost: Int32 = 0

    public init() {}

    // MARK: endpoints & pairing

    public func endpoints() async -> [InputEndpoint] {
        let paired = RemotePlayKeychain.all()
        let found = await PS5Discovery.search(timeout: 1.0)
        var out: [InputEndpoint] = paired.map { p in
            let live = found.first { $0.hostID == p.hostID }
            let status = live.map { $0.isAwake ? "ready" : "standby" } ?? "not found on LAN"
            return InputEndpoint(id: p.hostID, name: p.nickname, detail: "\(live?.host ?? p.lastHost) · paired · \(status)", kind: .remotePlay)
        }
        for c in found where !paired.contains(where: { $0.hostID == c.hostID }) {
            out.append(InputEndpoint(id: "unpaired:" + c.hostID, name: c.name,
                                     detail: "\(c.host) · \(c.hostType) · not paired — pair first", kind: .remotePlay))
        }
        return out
    }

    /// Pairs with a console. `accountID` is the PSN account id as base64 (8 bytes)
    /// or as a decimal number; `pin` is the 8-digit Link Device code.
    public func pair(host: String, accountID: String, pin: String) async throws -> PairedConsole {
        guard RemotePlayProvider.backendAvailable else { throw ProviderError(RemotePlayProvider.unavailableMessage) }
        guard let pinValue = UInt32(pin.filter(\.isNumber)), pin.filter(\.isNumber).count == 8 else {
            throw ProviderError("The PIN must be the 8 digits shown on the PS5")
        }
        guard let account = RemotePlayProvider.parseAccountID(accountID) else {
            throw ProviderError("PSN account id must be base64 (8 bytes) or its decimal value")
        }
        let consoles = await PS5Discovery.search(host: host, timeout: 2)
        let hostID = consoles.first?.hostID ?? host
        let creds: VRPCredentials = try await withCheckedThrowingContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                var out = VRPCredentials()
                var err = [CChar](repeating: 0, count: 256)
                var cancel: Int32 = 0
                let r = account.withUnsafeBufferPointer { acc in
                    vrp_register(host, acc.baseAddress, pinValue, false, &out, &err, err.count, &cancel)
                }
                if r == 0 { cont.resume(returning: out) } else { cont.resume(throwing: ProviderError(String(cString: err))) }
            }
        }
        var c = creds
        let key = withUnsafeBytes(of: &c.regist_key) { Data($0) }
        let morning = withUnsafeBytes(of: &c.morning) { Data($0) }
        let nick = withUnsafeBytes(of: &c.nickname) { String(cString: $0.bindMemory(to: CChar.self).baseAddress!) }
        let console = PairedConsole(hostID: hostID, nickname: nick.isEmpty ? (consoles.first?.name ?? "PS5") : nick,
                                    lastHost: host, registKey: key, morning: morning)
        try RemotePlayKeychain.save(console)
        return console
    }

    static func parseAccountID(_ s: String) -> [UInt8]? {
        let t = s.trimmingCharacters(in: .whitespacesAndNewlines)
        if let d = Data(base64Encoded: t), d.count == 8 { return [UInt8](d) }
        if let v = UInt64(t) { return withUnsafeBytes(of: v.littleEndian) { [UInt8]($0) } }
        return nil
    }

    static let unavailableMessage = "Remote Play backend not built. Run scripts/build-chiaki.sh, then rebuild Veyra."

    // MARK: session

    public func start(endpoint: InputEndpoint) async throws {
        await stop()
        guard RemotePlayProvider.backendAvailable else { throw ProviderError(RemotePlayProvider.unavailableMessage) }
        guard let console = RemotePlayKeychain.all().first(where: { $0.hostID == endpoint.id }) else {
            throw ProviderError("\(endpoint.name) is not paired. Pair it in Settings > Remote Play first.")
        }
        self.console = console
        userStopped = false
        reconnects = 0
        setState(.connecting(console.nickname))

        // Locate the console (DHCP may have moved it) and wake it from rest mode.
        var live = await PS5Discovery.search(host: console.lastHost, timeout: 1).first
        if live == nil { live = await PS5Discovery.search(timeout: 1.5).first { $0.hostID == console.hostID } }
        guard let found = live else { throw ProviderError("\(console.nickname) not found on the local network") }
        host = found.host
        if !found.isAwake {
            setState(.connecting("waking \(console.nickname)"))
            var creds = console.bridgeCredentials
            _ = vrp_wakeup(host, &creds)
            var awake = false
            for _ in 0..<30 {
                try await Task.sleep(nanoseconds: 1_000_000_000)
                if let c = await PS5Discovery.search(host: host, timeout: 0.5).first, c.isAwake { awake = true; break }
            }
            guard awake else { throw ProviderError("\(console.nickname) did not wake up") }
        }
        if host != console.lastHost {
            var updated = console
            updated.lastHost = host
            try? RemotePlayKeychain.save(updated)
        }
        try openSession()
    }

    private func openSession() throws {
        guard let console else { return }
        let (w, h) = settings.size
        let codec = settings.codec
        resetClock()
        if !controlsOnly {
            decoder = H26xDecoder(codec: codec) { [weak self] pb, submitted, decoded, userTime, tag in
                // Picture decoded from a damaged reference: hold the last good one.
                // It still occupied a slot in the stream, which the clock must count.
                if userTime < 0 { self?.pendingLost += 1; return }
                self?.decoded(pb, submitted: submitted, decoded: decoded, consoleIndex: tag >= 0 ? UInt16(truncatingIfNeeded: tag) : nil)
            }
            let fmt = VideoFormat(width: w, height: h, nominalFrameRate: Double(settings.fps), layout: .nv12VideoRange)
            format_.write { $0 = fmt }
            diag.write { $0.codec = codec.rawValue }
            sink?.provider(self, didChange: fmt)
        }

        let net = NetworkAdvisor.report(host: host)
        networkReport = net
        let bitrate = settings.bitrateKbps > 0 ? settings.bitrateKbps : net.recommendedBitrateKbps
        Log.remote.info("Remote Play \(net.summary, privacy: .public), bitrate \(bitrate) kbps")
        let b = Unmanaged.passRetained(CallbackBox(self))
        var creds = console.bridgeCredentials
        var err = [CChar](repeating: 0, count: 256)
        let dualsense = settings.controllerFeedback && settings.forwardGamepad
        feedback = dualsense ? ControllerFeedback() : nil
        let s = vrp_session_start(host, &creds, UInt32(w), UInt32(h), UInt32(settings.fps), UInt32(bitrate),
                                  codec == .hevc ? Int32(VRP_CODEC_H265) : Int32(VRP_CODEC_H264),
                                  rpVideo, rpEvent, rpAudioHeader, rpAudioFrame,
                                  dualsense, controlsOnly, rpFeedback, b.toOpaque(), &err, err.count)
        guard let s else {
            b.release()
            feedback = nil
            throw ProviderError("Session start failed: \(String(cString: err))")
        }
        session = s
        box = b
        startStats()
        // The forwarder also carries UI button presses, so it runs even when
        // controller forwarding is off (then it ignores physical controllers).
        let forward = settings.forwardGamepad
        gamepad = GamepadForwarder { [weak self] st in self?.send(controller: st) }
        gamepad?.ignorePhysical = !forward
    }

    public func stop() async {
        userStopped = true
        await withCheckedContinuation { (cont: CheckedContinuation<Void, Never>) in
            control.async { self.closeSession(); cont.resume() }
        }
        setState(.idle)
    }

    private func closeSession() {
        statsTimer?.cancel(); statsTimer = nil
        gamepad = nil
        if let s = session { vrp_session_stop(s) }   // joins: no callbacks after this
        session = nil
        box?.release(); box = nil
        feedback?.reset(); feedback = nil
        decoder?.invalidate(); decoder = nil
        audio.stop()
    }

    public func requestKeyframe() { control.async { if let s = self.session { _ = vrp_session_request_idr(s) } } }

    /// Presses the PS button from the app (tap: control center; hold: home screen).
    public func pressPSButton(hold: Bool = false) {
        guard let g = gamepad else { return }
        let bit = UInt32(VRP_BTN_PS)
        g.injected.write { $0 |= bit }
        DispatchQueue.global().asyncAfter(deadline: .now() + (hold ? 1.2 : 0.12)) {
            g.injected.write { $0 &= ~bit }
        }
    }

    /// On-screen controller (Play pane): held buttons, OR'ed with any physical pad.
    public func setVirtual(_ button: PadButton, pressed: Bool) {
        guard let g = gamepad else { return }
        switch button {
        case .l2: g.virtualAxes.write { $0.l2 = pressed ? 255 : 0 }
        case .r2: g.virtualAxes.write { $0.r2 = pressed ? 255 : 0 }
        default:
            let bit = button.bit
            g.injected.write { if pressed { $0 |= bit } else { $0 &= ~bit } }
        }
    }

    /// On-screen stick, -1...1 each axis (y up is negative, like the console).
    public func setVirtualStick(right: Bool, x: Double, y: Double) {
        guard let g = gamepad else { return }
        let vx = Int16(max(-32767, min(32767, x * 32767))), vy = Int16(max(-32767, min(32767, y * 32767)))
        g.virtualAxes.write { if right { $0.rx = vx; $0.ry = vy } else { $0.lx = vx; $0.ly = vy } }
    }

    /// Keyboard and mouse mapped onto the controller (KeyboardMapping), merged
    /// with the physical pad and the on-screen controller.
    public func setKeyboard(_ state: MappedPadState) {
        guard let g = gamepad else { return }
        g.keyboard.write { $0 = state }
        g.sendNow()           // don't wait for the next 1 ms poll
    }

    /// What the console is being sent right now (all inputs merged), nil without a session.
    public var livePad: PadSnapshot? { gamepad.map { PadSnapshot($0.lastSent.snapshot) } }

    /// True while a session can take input.
    public var acceptsInput: Bool { gamepad != nil }

    fileprivate func send(controller st: VRPController) {
        control.async { var c = st; if let s = self.session { _ = vrp_session_set_controller(s, &c) } }
    }

    private func setState(_ s: ProviderState) {
        state_.write { $0 = s }
        if controlsOnly { Log.remote.info("Remote Play controls link: \(s.label, privacy: .public)"); return }
        sink?.provider(self, didChange: s)
    }

    // MARK: callbacks (chiaki threads)

    /// Set when a frame was lost or decoded against a substitute reference:
    /// following P-frames show smeared blocks until the next keyframe, so the
    /// last good picture is held instead (decoding continues to keep state).
    private var corruptSince: Double?
    private var lastIdrRequest: Double = 0
    public private(set) var corruptHolds: UInt64 = 0
    private var reportedHolds: UInt64 = 0

    fileprivate func onVideo(_ buf: UnsafePointer<UInt8>, _ size: Int, lost: Int32, recovered: Bool, index: UInt16) -> Bool {
        if controlsOnly { return true }
        let now = HostClock.now()
        let bytes = UnsafeBufferPointer(start: buf, count: size)
        if lost > 0 { pendingLost += lost; diag.write { $0.framesDroppedBySource += UInt64(lost) } }
        if H26xDecoder.isKeyframe(bytes, codec: settings.codec) {
            corruptSince = nil
        } else if lost > 0 || recovered {
            if corruptSince == nil { corruptSince = now; corruptHolds += 1 }
            if now - lastIdrRequest > 0.25 {        // ask the console for a clean picture
                lastIdrRequest = now
                requestKeyframe()
            }
        }
        // Give up holding after 0.7 s (some streams refresh without IDR frames).
        if let c = corruptSince, now - c > 0.7 { corruptSince = nil }
        let hide = corruptSince != nil
        return decoder?.decode(bytes, userTime: hide ? -now : now, tag: Int64(index)) ?? false
    }

    fileprivate func onEvent(type: Int32, code: Int32, message: String) {
        switch Int(type) {
        case Int(VRP_EVENT_CONNECTED):
            reconnects = 0
            setState(.running)
            Log.remote.info("Remote Play connected")
        case Int(VRP_EVENT_QUIT):
            diag.write { $0.record(error: "Session ended: \(message)") }
            guard !userStopped else { return }
            control.async { [weak self] in self?.handleDisconnect(reason: message) }
        case Int(VRP_EVENT_LOGIN_PIN_REQUEST):
            let incorrect = code != 0
            Task { [weak self] in
                guard let self, let handler = self.loginPinHandler, let pin = await handler(incorrect) else { return }
                self.control.async { if let s = self.session { _ = vrp_session_set_login_pin(s, pin) } }
            }
        case Int(VRP_EVENT_FEC_FAILURE):
            diag.write { $0.record(error: "Unrecoverable packet loss (keyframe requested)") }
        default: break
        }
    }

    private func handleDisconnect(reason: String) {
        closeSession()
        reconnects += 1
        guard reconnects <= 5 else {
            setState(.failed("Connection lost: \(reason)"))
            return
        }
        let delay = min(8.0, pow(2.0, Double(reconnects - 1)))
        setState(.interrupted("connection lost (\(reason)) — retrying in \(Int(delay)) s"))
        control.asyncAfter(deadline: .now() + delay) { [weak self] in
            guard let self, !self.userStopped else { return }
            do { try self.openSession() } catch { self.handleDisconnect(reason: error.localizedDescription) }
        }
    }

    fileprivate func onAudioHeader(channels: UInt32, rate: UInt32, frameSize: UInt32) {
        guard settings.playAudio, !controlsOnly else { return }
        audio.configure(channels: Int(channels), rate: Double(rate), frameSize: Int(frameSize))
    }

    fileprivate func onFeedback(kind: Int32, _ data: UnsafePointer<UInt8>, _ size: Int) {
        feedback?.handle(kind: kind, data: data, size: size)
    }

    fileprivate func onAudioFrame(_ buf: UnsafePointer<UInt8>, _ size: Int) {
        guard settings.playAudio, !controlsOnly else { return }
        audio.push(packet: Data(bytes: buf, count: size))
    }

    // MARK: decode output and de-jitter clock

    private func resetClock() {
        clock = StreamClock(period: 1.0 / Double(max(1, settings.fps)))
        frameIndex = 0
        jitter.reset()
        pendingLost = 0
    }

    private func decoded(_ pb: CVPixelBuffer, submitted: Double, decoded: Double, consoleIndex: UInt16?) {
        let sample = clock.next(arrival: decoded, consoleIndex: consoleIndex, lost: Int(pendingLost))
        pendingLost = 0
        frameIndex = sample.restarted ? 0 : frameIndex + 1 + Int64(sample.missing)
        let hostTime = sample.hostTime
        jitter.add((decoded - hostTime) * 1000)
        decodeMs.add((decoded - submitted) * 1000)
        sequence += 1
        diag.write { $0.framesReceived += 1 }
        if sequence == 1 {
            Log.remote.info("First Remote Play picture decoded")
            if case .running = state {} else { setState(.running) }
        }
        let frame = VideoFrame(pixelBuffer: pb,
                               timestamp: FrameTimestamp(presentation: CMTime(value: CMTimeValue(frameIndex), timescale: CMTimeScale(settings.fps)),
                                                         hostTime: hostTime, arrival: decoded),
                               sequence: sequence, lostBefore: sample.missing, source: .remotePlay)
        sink?.provider(self, didOutput: frame)
    }

    private func startStats() {
        let t = DispatchSource.makeTimerSource(queue: control)
        var tick = 0
        t.schedule(deadline: .now() + 1, repeating: 1)
        t.setEventHandler { [weak self] in
            guard let self, let s = self.session else { return }
            var st = VRPStats()
            vrp_session_stats(s, &st)
            let dRx = st.packets_received &- self.lastPackets.0, dLost = st.packets_lost &- self.lastPackets.1
            self.lastPackets = (st.packets_received, st.packets_lost)
            let loss = dRx + dLost > 0 ? Double(dLost) / Double(dRx + dLost) * 100 : 0
            let jit = self.jitter.isEmpty ? nil : self.jitter.percentile(0.95) - self.jitter.percentile(0.05)
            let dec = self.decodeMs.isEmpty ? nil : self.decodeMs.mean
            self.diag.write {
                $0.packetLossPercent = loss
                $0.bitrateMbps = st.measured_bitrate_mbps > 0 ? st.measured_bitrate_mbps : nil
                $0.jitterMs = jit
                $0.decodeLatencyMs = dec
            }
            tick += 1
            if self.corruptHolds > self.reportedHolds {
                self.reportedHolds = self.corruptHolds
                self.diag.write { $0.streamDamage = self.corruptHolds }
                self.diag.write { $0.record(error: "Stream damaged in transit \(self.corruptHolds)× — held the last good picture until a keyframe. Ethernet or a lower bitrate reduces this.") }
            }
            // Stream health hints (first 30 s): video samples vs decoded pictures.
            let decoded = self.diag.snapshot.framesReceived
            let errs = self.decoder?.decodeErrors ?? 0
            let line = "stream t+\(tick)s: packets rx \(st.packets_received) lost \(st.packets_lost), video samples \(st.video_samples), decoded \(decoded), decode errors \(errs)"
            if tick <= 30 || tick % 60 == 0 { FileHandle.standardError.write((line + "\n").data(using: .utf8)!) }
            if (tick == 10 || tick == 30) && !self.controlsOnly {
                if st.video_samples == 0 {
                    self.diag.write { $0.record(error: "Connected but no video after \(tick) s (packets rx \(st.packets_received)). UDP stream ports 9296/9297 blocked, or the console refused the video profile.") }
                } else if decoded == 0 {
                    self.diag.write { $0.record(error: "Receiving video (\(st.video_samples) samples) but VideoToolbox decoded nothing (\(errs) errors). Try codec H.264 in Remote Play settings.") }
                }
            }
            if tick % 2 == 0 {
                let host = self.host
                Task { [weak self] in
                    if let c = await PS5Discovery.search(host: host, timeout: 0.5).first {
                        self?.diag.write {
                            $0.networkRttMs = c.rttMs
                            $0.runningAppName = c.runningAppName
                            $0.runningAppTitleID = c.runningAppTitleID
                        }
                    }
                }
            }
        }
        t.resume()
        statsTimer = t
    }
}

// MARK: - C callback trampolines

private final class CallbackBox {
    weak var provider: RemotePlayProvider?
    init(_ p: RemotePlayProvider) { provider = p }
}

private func provider(_ user: UnsafeMutableRawPointer?) -> RemotePlayProvider? {
    guard let user else { return nil }
    return Unmanaged<CallbackBox>.fromOpaque(user).takeUnretainedValue().provider
}

private let rpVideo: vrp_video_cb = { buf, size, lost, recovered, index, user in
    guard let buf, let p = provider(user) else { return true }
    return p.onVideo(buf, size, lost: lost, recovered: recovered, index: index)
}
private let rpEvent: vrp_event_cb = { type, code, msg, user in
    provider(user)?.onEvent(type: type, code: code, message: msg.map { String(cString: $0) } ?? "")
}
private let rpAudioHeader: vrp_audio_header_cb = { ch, rate, fs, user in
    provider(user)?.onAudioHeader(channels: ch, rate: rate, frameSize: fs)
}
private let rpFeedback: vrp_feedback_cb = { kind, data, size, user in
    guard let data else { return }
    provider(user)?.onFeedback(kind: kind, data, size)
}
private let rpAudioFrame: vrp_audio_frame_cb = { buf, size, user in
    guard let buf else { return }
    provider(user)?.onAudioFrame(buf, size)
}

// MARK: - Gamepad forwarding (GameController -> DualSense layout)

final class GamepadForwarder {
    private var timer: DispatchSourceTimer?
    private let send: (VRPController) -> Void
    private var last = VRPController() { didSet { lastSent.write { $0 = last } } }
    /// `last`, readable from the UI thread.
    let lastSent = Locked(VRPController())
    private var observers: [NSObjectProtocol] = []
    /// Buttons pressed from the app UI (PS button without a controller), OR'ed in.
    let injected = Locked<UInt32>(0)
    /// On-screen sticks and triggers; non-zero values override the physical pad.
    let virtualAxes = Locked(VirtualAxes())
    /// Mapped keyboard/mouse input; like the on-screen controller, it wins over the physical pad.
    let keyboard = Locked(MappedPadState())
    var ignorePhysical = false

    /// Polling and controller callbacks run here, serialised (poll() is not reentrant).
    private let queue = DispatchQueue(label: "veyra.gamepad", qos: .userInteractive)

    init(send: @escaping (VRPController) -> Void) {
        self.send = send
        GCController.shouldMonitorBackgroundEvents = true
        // macOS reserves the controller's Home/PS button for Launchpad or the
        // game overlay. While streaming, ask it to deliver the press to Veyra
        // instead so the PS button reaches the console.
        GCController.controllers().forEach(attach)
        observers.append(NotificationCenter.default.addObserver(forName: .GCControllerDidConnect, object: nil, queue: .main) { [weak self] n in
            (n.object as? GCController).map { self?.attach($0) }
        })
        // Input is event driven (each controller report is forwarded the moment
        // it arrives); the 1 kHz poll only catches the injected UI buttons and
        // anything a callback missed.
        let t = DispatchSource.makeTimerSource(flags: .strict, queue: queue)
        t.schedule(deadline: .now(), repeating: .milliseconds(1), leeway: .microseconds(250))
        t.setEventHandler { [weak self] in self?.poll() }
        t.resume()
        timer = t
    }

    deinit {
        timer?.cancel()
        observers.forEach(NotificationCenter.default.removeObserver)
        // Give the Home button and the callbacks back.
        GCController.controllers().forEach {
            $0.extendedGamepad?.buttonHome?.preferredSystemGestureState = .enabled
            $0.extendedGamepad?.valueChangedHandler = nil
            $0.handlerQueue = .main
        }
    }

    private func attach(_ c: GCController) {
        GamepadForwarder.claimHomeButton(c)
        c.handlerQueue = queue
        c.extendedGamepad?.valueChangedHandler = { [weak self] _, _ in self?.poll() }
    }

    /// Forward the current state right away (keyboard events).
    func sendNow() { queue.async { [weak self] in self?.poll() } }

    static func claimHomeButton(_ c: GCController) {
        c.extendedGamepad?.buttonHome?.preferredSystemGestureState = .disabled
        c.extendedGamepad?.buttonMenu.preferredSystemGestureState = .disabled
        c.extendedGamepad?.buttonOptions?.preferredSystemGestureState = .disabled
    }

    private func poll() {
        var s = VRPController()
        let extra = injected.snapshot
        let va = virtualAxes.snapshot
        let kb = keyboard.snapshot
        func overlay(_ s: inout VRPController) {
            s.buttons |= extra | kb.buttons
            s.l2 = max(s.l2, va.l2, kb.l2)
            s.r2 = max(s.r2, va.r2, kb.r2)
            if va.lx != 0 || va.ly != 0 { s.left_x = va.lx; s.left_y = va.ly }
            if va.rx != 0 || va.ry != 0 { s.right_x = va.rx; s.right_y = va.ry }
            if kb.lx != 0 || kb.ly != 0 { s.left_x = kb.lx; s.left_y = kb.ly }
            if kb.rx != 0 || kb.ry != 0 { s.right_x = kb.rx; s.right_y = kb.ry }
        }
        guard !ignorePhysical, let pad = GCController.current?.extendedGamepad else {
            overlay(&s)
            if s.buttons != last.buttons || s.l2 != last.l2 || s.r2 != last.r2 || s.left_x != last.left_x || s.left_y != last.left_y
                || s.right_x != last.right_x || s.right_y != last.right_y { last = s; send(s) }
            return
        }
        func bit(_ b: Bool, _ v: Int32) { if b { s.buttons |= UInt32(v) } }
        bit(pad.buttonA.isPressed, Int32(VRP_BTN_CROSS))
        bit(pad.buttonB.isPressed, Int32(VRP_BTN_CIRCLE))
        bit(pad.buttonX.isPressed, Int32(VRP_BTN_SQUARE))
        bit(pad.buttonY.isPressed, Int32(VRP_BTN_TRIANGLE))
        bit(pad.dpad.left.isPressed, Int32(VRP_BTN_DPAD_LEFT))
        bit(pad.dpad.right.isPressed, Int32(VRP_BTN_DPAD_RIGHT))
        bit(pad.dpad.up.isPressed, Int32(VRP_BTN_DPAD_UP))
        bit(pad.dpad.down.isPressed, Int32(VRP_BTN_DPAD_DOWN))
        bit(pad.leftShoulder.isPressed, Int32(VRP_BTN_L1))
        bit(pad.rightShoulder.isPressed, Int32(VRP_BTN_R1))
        bit(pad.leftThumbstickButton?.isPressed ?? false, Int32(VRP_BTN_L3))
        bit(pad.rightThumbstickButton?.isPressed ?? false, Int32(VRP_BTN_R3))
        bit(pad.buttonMenu.isPressed, Int32(VRP_BTN_OPTIONS))
        bit(pad.buttonOptions?.isPressed ?? false, Int32(VRP_BTN_CREATE))
        bit(pad.buttonHome?.isPressed ?? false, Int32(VRP_BTN_PS))
        if let ds = pad as? GCDualSenseGamepad { bit(ds.touchpadButton.isPressed, Int32(VRP_BTN_TOUCHPAD)) }
        // Deadzones: worn sticks and triggers report small non-zero values at rest,
        // and a DualSense's adaptive-trigger motor (vibration/weapon effects from
        // the console) nudges the arm by itself: 4 % read as random L2/R2 presses.
        // Past the deadzone the range is rescaled so a full pull is still 255.
        // While the console runs a vibration effect on a trigger, its motor
        // moves the arm well past 12 %: use 30 % there.
        let shaking = vibratingTriggers.snapshot
        func trig(_ v: Float, _ vibrating: Bool) -> UInt8 {
            let dz: Float = vibrating ? 0.30 : 0.12
            return v < dz ? 0 : UInt8(min(255, (v - dz) / (1 - dz) * 255))
        }
        s.l2 = trig(pad.leftTrigger.value, shaking.left)
        s.r2 = trig(pad.rightTrigger.value, shaking.right)
        func stick(_ x: Float, _ y: Float) -> (Int16, Int16) {
            let m = (x * x + y * y).squareRoot()
            guard m > 0.08 else { return (0, 0) }
            let k = min(1, (m - 0.08) / 0.92) / m          // radial deadzone, rescaled to full range
            return (Int16(max(-32767, min(32767, x * k * 32767))), Int16(max(-32767, min(32767, -y * k * 32767))))
        }
        (s.left_x, s.left_y) = stick(pad.leftThumbstick.xAxis.value, pad.leftThumbstick.yAxis.value)
        (s.right_x, s.right_y) = stick(pad.rightThumbstick.xAxis.value, pad.rightThumbstick.yAxis.value)
        overlay(&s)
        if s.buttons != last.buttons || s.l2 != last.l2 || s.r2 != last.r2 || s.left_x != last.left_x || s.left_y != last.left_y
            || s.right_x != last.right_x || s.right_y != last.right_y {
            last = s
            send(s)
        }
    }
}

struct VirtualAxes { var lx: Int16 = 0, ly: Int16 = 0, rx: Int16 = 0, ry: Int16 = 0, l2: UInt8 = 0, r2: UInt8 = 0 }

/// DualSense buttons for the on-screen controller.
public enum PadButton: CaseIterable, Sendable {
    case cross, circle, square, triangle, up, down, left, right, l1, r1, l2, r2, l3, r3, options, create, touchpad, ps
    var bit: UInt32 {
        switch self {
        case .cross: return UInt32(VRP_BTN_CROSS)
        case .circle: return UInt32(VRP_BTN_CIRCLE)
        case .square: return UInt32(VRP_BTN_SQUARE)
        case .triangle: return UInt32(VRP_BTN_TRIANGLE)
        case .up: return UInt32(VRP_BTN_DPAD_UP)
        case .down: return UInt32(VRP_BTN_DPAD_DOWN)
        case .left: return UInt32(VRP_BTN_DPAD_LEFT)
        case .right: return UInt32(VRP_BTN_DPAD_RIGHT)
        case .l1: return UInt32(VRP_BTN_L1)
        case .r1: return UInt32(VRP_BTN_R1)
        case .l3: return UInt32(VRP_BTN_L3)
        case .r3: return UInt32(VRP_BTN_R3)
        case .options: return UInt32(VRP_BTN_OPTIONS)
        case .create: return UInt32(VRP_BTN_CREATE)
        case .touchpad: return UInt32(VRP_BTN_TOUCHPAD)
        case .ps: return UInt32(VRP_BTN_PS)
        case .l2, .r2: return 0
        }
    }
}


// MARK: - live controller state (UI)

/// Controller state in console units, for drawing the controller.
public struct PadSnapshot: Sendable, Equatable {
    public var buttons: UInt32 = 0
    public var l2: UInt8 = 0, r2: UInt8 = 0
    public var lx: Int16 = 0, ly: Int16 = 0, rx: Int16 = 0, ry: Int16 = 0
    public init() {}
    init(_ c: VRPController) {
        buttons = c.buttons; l2 = c.l2; r2 = c.r2
        lx = c.left_x; ly = c.left_y; rx = c.right_x; ry = c.right_y
    }

    public func isDown(_ b: PadButton) -> Bool {
        switch b {
        case .l2: return l2 > 20
        case .r2: return r2 > 20
        default: return buttons & b.bit != 0
        }
    }

    /// The controller connected to this Mac, read directly (no session needed).
    @MainActor public static func physical() -> PadSnapshot? {
        guard let pad = GCController.current?.extendedGamepad else { return nil }
        var s = PadSnapshot()
        func bit(_ on: Bool, _ b: PadButton) { if on { s.buttons |= b.bit } }
        bit(pad.buttonA.isPressed, .cross); bit(pad.buttonB.isPressed, .circle)
        bit(pad.buttonX.isPressed, .square); bit(pad.buttonY.isPressed, .triangle)
        bit(pad.dpad.up.isPressed, .up); bit(pad.dpad.down.isPressed, .down)
        bit(pad.dpad.left.isPressed, .left); bit(pad.dpad.right.isPressed, .right)
        bit(pad.leftShoulder.isPressed, .l1); bit(pad.rightShoulder.isPressed, .r1)
        bit(pad.leftThumbstickButton?.isPressed ?? false, .l3); bit(pad.rightThumbstickButton?.isPressed ?? false, .r3)
        bit(pad.buttonMenu.isPressed, .options); bit(pad.buttonOptions?.isPressed ?? false, .create)
        bit(pad.buttonHome?.isPressed ?? false, .ps)
        if let ds = pad as? GCDualSenseGamepad { bit(ds.touchpadButton.isPressed, .touchpad) }
        s.l2 = UInt8(min(255, pad.leftTrigger.value * 255)); s.r2 = UInt8(min(255, pad.rightTrigger.value * 255))
        func ax(_ v: Float) -> Int16 { Int16(max(-32767, min(32767, v * 32767))) }
        s.lx = ax(pad.leftThumbstick.xAxis.value); s.ly = ax(-pad.leftThumbstick.yAxis.value)
        s.rx = ax(pad.rightThumbstick.xAxis.value); s.ry = ax(-pad.rightThumbstick.yAxis.value)
        return s
    }
}

/// Gyroscope/accelerometer of the controller connected to this Mac.
public struct PadMotion: Sendable, Equatable {
    /// Gravity in g, controller axes (x right, y up out of the face, z toward the player).
    public var gravity: (x: Double, y: Double, z: Double)
    /// Rotation rate, rad/s.
    public var rotation: (x: Double, y: Double, z: Double)

    public static func == (a: Self, b: Self) -> Bool {
        a.gravity == b.gravity && a.rotation == b.rotation
    }

    @MainActor public static func read() -> PadMotion? {
        guard let m = GCController.current?.motion else { return nil }
        if m.sensorsRequireManualActivation && !m.sensorsActive { m.sensorsActive = true }
        let g = m.hasGravityAndUserAcceleration ? m.gravity : m.acceleration
        let r = m.hasRotationRate ? m.rotationRate : GCRotationRate(x: 0, y: 0, z: 0)
        return PadMotion(gravity: (g.x, g.y, g.z), rotation: (r.x, r.y, r.z))
    }
}
