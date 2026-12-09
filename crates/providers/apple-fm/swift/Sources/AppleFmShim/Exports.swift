import Foundation

/// Version of the C interface. Rust checks it when the library is loaded.
public let afmShimVersion: UInt32 = 1

public typealias AfmEventCallback = @convention(c) (
    UnsafeMutableRawPointer?, UnsafePointer<UInt8>?, Int
) -> Void

@_cdecl("afm_shim_version")
public func afm_shim_version() -> UInt32 { afmShimVersion }

@_cdecl("afm_free")
public func afm_free(_ s: UnsafeMutablePointer<CChar>?) {
    free(s)
}

@_cdecl("afm_availability")
public func afm_availability(_ req: UnsafePointer<UInt8>?, _ len: Int) -> UnsafeMutablePointer<CChar>? {
    let data = req.map { Data(bytes: $0, count: len) } ?? Data()
    return strdup(Availability.report(requestJSON: data))
}

@_cdecl("afm_start")
public func afm_start(
    _ req: UnsafePointer<UInt8>?,
    _ len: Int,
    _ ctx: UnsafeMutableRawPointer?,
    _ onEvent: AfmEventCallback?
) -> UnsafeMutableRawPointer? {
    let data = req.map { Data(bytes: $0, count: len) } ?? Data()
    let handle = RequestHandle(ctx: ctx, callback: onEvent)
    handle.start(requestJSON: data)
    return Unmanaged.passRetained(handle).toOpaque()
}

@_cdecl("afm_cancel")
public func afm_cancel(_ handle: UnsafeMutableRawPointer?) {
    guard let handle else { return }
    Unmanaged<RequestHandle>.fromOpaque(handle).takeUnretainedValue().cancel()
}

@_cdecl("afm_release")
public func afm_release(_ handle: UnsafeMutableRawPointer?) {
    guard let handle else { return }
    Unmanaged<RequestHandle>.fromOpaque(handle).release()
}
