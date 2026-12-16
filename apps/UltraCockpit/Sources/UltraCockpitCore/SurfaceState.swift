public enum SurfaceTickerState {
    public static func hasVisibleSurface(popover: Bool, controlCentre: Bool) -> Bool {
        popover || controlCentre
    }
}

public enum DaemonInstanceTracker {
    public static func previousSequenceAfterInstanceChange(previousInstance: UInt64?, currentInstance: UInt64, previousSequence: UInt64?) -> UInt64? {
        changed(previous: previousInstance, current: currentInstance) ? nil : previousSequence
    }

    public static func changed(previous: UInt64?, current: UInt64) -> Bool {
        current != 0 && previous != nil && previous != current
    }
}
