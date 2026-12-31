import Foundation
import Metal

@main struct GlassCursorMotionTests {
    static func main() {
        guard glassSelectionAllowed() else { print("SKIP: native handoff blocked by accessibility policy"); return }
        guard let device = MTLCreateSystemDefaultDevice(), let queue = device.makeCommandQueue() else {
            fatalError("Native handoff test requires Metal")
        }
        let desc = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm,
                                                           width: 128, height: 128, mipmapped: false)
        desc.usage = [.renderTarget, .shaderRead]
        let texture = device.makeTexture(descriptor: desc)!
        let q: [Float] = [30, 30, 40, 30, 40, 52, 30, 52]
        let v: [Float] = [0, 0], clip: [Float] = [0, 0, 128, 128]
        func update(_ enabled: Bool = true, _ placed: Bool = true) -> Bool {
            q.withUnsafeBufferPointer { q in v.withUnsafeBufferPointer { v in clip.withUnsafeBufferPointer { c in
                glassUpdate(q.baseAddress!, v.baseAddress!, c.baseAddress!, enabled, placed, placed)
            } } }
        }
        func frame() {
            let cb = queue.makeCommandBuffer()!
            glassEncode(Unmanaged.passUnretained(cb as AnyObject).toOpaque(),
                        Unmanaged.passUnretained(texture as AnyObject).toOpaque(), 1)
            cb.commit(); cb.waitUntilCompleted()
            precondition(cb.status == .completed)
        }
        // No installed window or config is needed: exercise the actual exported bridge
        // against the same command-buffer/texture objects used by Rune's native hook.
        glassAttach(Unmanaged.passUnretained(texture as AnyObject).toOpaque())
        precondition(!update(), "ordinary cursor remains until a native backend is proven")
        frame()
        frame() // extra frame must not lose the readiness notification
        precondition(glassAnimating(), "readiness survives encoded frames until UI acknowledgement")
        precondition(update())
        frame()
        precondition(!glassAnimating(), "acknowledged settled native frame must stop waking")
        precondition(update(true, false), "tab/workspace layout gap retains renderer ownership")
        frame()
        precondition(update())
        frame()
        precondition(!update(false), "true popup/disabled policy restores fallback")
        frame()
        precondition(update(), "reenabling a ready backend does not flash fallback")
        frame()
        print("PASS: real Metal bridge readiness, layout gap, disable and reenable")
    }
}