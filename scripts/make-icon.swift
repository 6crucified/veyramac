// Draws Pixel's app icon (1024 px PNG) with Core Graphics.
//   swift scripts/make-icon.swift assets/icon-1024.png
// The mark: a mint "pixel" moving up-right, with two fading copies behind it,
// the in-between pictures Pixel generates.
import AppKit
import CoreGraphics

let out = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "icon-1024.png"
let S: CGFloat = 1024
let cs = CGColorSpace(name: CGColorSpace.displayP3)!
let ctx = CGContext(data: nil, width: Int(S), height: Int(S), bitsPerComponent: 8, bytesPerRow: 0,
                    space: cs, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!

func rgb(_ hex: UInt32, _ a: CGFloat = 1) -> CGColor {
    CGColor(colorSpace: cs, components: [CGFloat((hex >> 16) & 255) / 255, CGFloat((hex >> 8) & 255) / 255, CGFloat(hex & 255) / 255, a])!
}

// macOS icon grid: 824 pt plate centred on 1024, drop shadow below.
let plate = CGRect(x: 100, y: 100, width: 824, height: 824)
let platePath = CGPath(roundedRect: plate, cornerWidth: 186, cornerHeight: 186, transform: nil)

ctx.saveGState()
ctx.setShadow(offset: CGSize(width: 0, height: -10), blur: 28, color: rgb(0x000000, 0.45))
ctx.addPath(platePath); ctx.setFillColor(rgb(0x0b0b0d)); ctx.fillPath()
ctx.restoreGState()

// Plate: dark vertical gradient + faint mint glow from the top right.
ctx.saveGState()
ctx.addPath(platePath); ctx.clip()
let bgGrad = CGGradient(colorsSpace: cs, colors: [rgb(0x1c1d22), rgb(0x09090b)] as CFArray, locations: [0, 1])!
ctx.drawLinearGradient(bgGrad, start: CGPoint(x: 0, y: plate.maxY), end: CGPoint(x: 0, y: plate.minY), options: [])
let glow = CGGradient(colorsSpace: cs, colors: [rgb(0x78ffb8, 0.22), rgb(0x78ffb8, 0)] as CFArray, locations: [0, 1])!
ctx.drawRadialGradient(glow, startCenter: CGPoint(x: 660, y: 660), startRadius: 0, endCenter: CGPoint(x: 660, y: 660), endRadius: 520, options: [])
ctx.restoreGState()

// Hairline rim.
ctx.addPath(CGPath(roundedRect: plate.insetBy(dx: 1.5, dy: 1.5), cornerWidth: 185, cornerHeight: 185, transform: nil))
ctx.setStrokeColor(rgb(0xffffff, 0.08)); ctx.setLineWidth(3); ctx.strokePath()

// The mark. Square side 300, steps of 92 px along the diagonal.
let side: CGFloat = 300, step: CGFloat = 92, r: CGFloat = 64
let front = CGPoint(x: 512 + step, y: 512 + step)   // centre of the front square
func square(_ c: CGPoint) -> CGPath {
    CGPath(roundedRect: CGRect(x: c.x - side / 2, y: c.y - side / 2, width: side, height: side), cornerWidth: r, cornerHeight: r, transform: nil)
}
for (i, a) in [(2, 0.16), (1, 0.38)] as [(CGFloat, CGFloat)] {
    let c = CGPoint(x: front.x - step * i, y: front.y - step * i)
    ctx.addPath(square(c)); ctx.setFillColor(rgb(0x78ffb8, a * 0.55)); ctx.fillPath()
    ctx.addPath(square(c)); ctx.setStrokeColor(rgb(0x78ffb8, a)); ctx.setLineWidth(6); ctx.strokePath()
}
// Front square: mint with a soft glow and a lighter top edge.
ctx.saveGState()
ctx.setShadow(offset: .zero, blur: 60, color: rgb(0x78ffb8, 0.55))
ctx.addPath(square(front)); ctx.setFillColor(rgb(0x78ffb8)); ctx.fillPath()
ctx.restoreGState()
ctx.saveGState()
ctx.addPath(square(front)); ctx.clip()
let sheen = CGGradient(colorsSpace: cs, colors: [rgb(0xc8ffe2), rgb(0x78ffb8), rgb(0x4fe39a)] as CFArray, locations: [0, 0.45, 1])!
ctx.drawLinearGradient(sheen, start: CGPoint(x: front.x - side / 2, y: front.y + side / 2), end: CGPoint(x: front.x + side / 2, y: front.y - side / 2), options: [])
ctx.restoreGState()

let img = ctx.makeImage()!
let rep = NSBitmapImageRep(cgImage: img)
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: out))
print("wrote \(out)")
