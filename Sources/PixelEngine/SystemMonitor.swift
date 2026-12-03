// SPDX-License-Identifier: GPL-3.0-only
// Thermal state, memory pressure/footprint and GPU utilisation.
import Darwin
import Foundation
import IOKit

final class SystemMonitor: @unchecked Sendable {
    var onThermalChange: (() -> Void)?
    var onMemoryPressure: ((_ critical: Bool) -> Void)?
    private var observer: NSObjectProtocol?
    private let pressure = DispatchSource.makeMemoryPressureSource(eventMask: [.warning, .critical], queue: .global(qos: .utility))

    init() {
        observer = NotificationCenter.default.addObserver(forName: ProcessInfo.thermalStateDidChangeNotification, object: nil, queue: nil) { [weak self] _ in
            self?.onThermalChange?()
        }
        pressure.setEventHandler { [weak self] in
            guard let self else { return }
            self.onMemoryPressure?(self.pressure.data.contains(.critical))
        }
        pressure.resume()
    }

    deinit {
        observer.map(NotificationCenter.default.removeObserver)
        pressure.cancel()
    }

    var thermalState: ProcessInfo.ThermalState { ProcessInfo.processInfo.thermalState }

    var thermalLabel: String {
        switch thermalState {
        case .nominal: return "nominal"
        case .fair: return "fair"
        case .serious: return "serious (quality reduced)"
        case .critical: return "critical"
        @unknown default: return "unknown"
        }
    }

    /// Physical footprint (what Activity Monitor shows as Memory), MB.
    func memoryFootprintMB() -> Double {
        var info = task_vm_info_data_t()
        var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<natural_t>.size)
        let r = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) { task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count) }
        }
        return r == KERN_SUCCESS ? Double(info.phys_footprint) / 1_048_576 : 0
    }

    /// Whole-GPU utilisation from the AGX driver's PerformanceStatistics (all
    /// processes, not just Pixel). nil when the driver does not publish it.
    func gpuUtilization() -> Double? {
        var it: io_iterator_t = 0
        guard IOServiceGetMatchingServices(kIOMainPortDefault, IOServiceMatching("IOAccelerator"), &it) == KERN_SUCCESS else { return nil }
        defer { IOObjectRelease(it) }
        var result: Double?
        while case let svc = IOIteratorNext(it), svc != 0 {
            defer { IOObjectRelease(svc) }
            var props: Unmanaged<CFMutableDictionary>?
            guard IORegistryEntryCreateCFProperties(svc, &props, kCFAllocatorDefault, 0) == KERN_SUCCESS,
                  let dict = props?.takeRetainedValue() as? [String: Any],
                  let perf = dict["PerformanceStatistics"] as? [String: Any] else { continue }
            if let u = perf["Device Utilization %"] as? NSNumber { result = u.doubleValue }
            else if let u = perf["GPU Activity(%)"] as? NSNumber { result = u.doubleValue }
        }
        return result
    }
}
