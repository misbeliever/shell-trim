// Draws the frames that render-demo.py collected as an animated GIF. macOS only.
//     swift scripts/draw-gif.swift frames.json demo.gif
import AppKit
import ImageIO
import UniformTypeIdentifiers

struct Span: Decodable { let row: Int, col: Int, text: String, color: String, bold: Bool, back: String? }
struct Frame: Decodable { let title: String, seconds: Double, spans: [Span] }
struct Movie: Decodable { let cols: Int, rows: Int, frames: [Frame] }

func color(_ hex: String) -> NSColor {
    let n = Int(hex.dropFirst(), radix: 16)!
    return NSColor(srgbRed: CGFloat(n >> 16) / 255, green: CGFloat(n >> 8 & 255) / 255,
                   blue: CGFloat(n & 255) / 255, alpha: 1)
}

let movie = try JSONDecoder().decode(Movie.self, from: Data(contentsOf: URL(fileURLWithPath: CommandLine.arguments[1])))
let scale: CGFloat = 1.5, margin: CGFloat = 20, bar: CGFloat = 34, line: CGFloat = 16
let regular = NSFont(name: "Menlo-Regular", size: 13)!, bold = NSFont(name: "Menlo-Bold", size: 13)!
let cell = regular.maximumAdvancement.width
let width = CGFloat(movie.cols) * cell + 2 * margin
let height = bar + CGFloat(movie.rows) * line + 20

func draw(_ frame: Frame) -> CGImage {
    let context = CGContext(data: nil, width: Int(width * scale), height: Int(height * scale), bitsPerComponent: 8,
                            bytesPerRow: 0, space: CGColorSpace(name: CGColorSpace.sRGB)!,
                            bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
    context.scaleBy(x: scale, y: scale)
    context.setShouldSmoothFonts(false)
    NSGraphicsContext.current = NSGraphicsContext(cgContext: context, flipped: false)
    color("#0b141e").setFill()
    NSRect(x: 0, y: 0, width: width, height: height).fill()
    color("#16202b").setFill()
    NSRect(x: 0, y: height - bar, width: width, height: bar).fill()
    for (n, dot) in ["#ff5f57", "#febc2e", "#28c840"].enumerated() {
        color(dot).setFill()
        NSBezierPath(ovalIn: NSRect(x: 18 + CGFloat(n) * 20, y: height - bar / 2 - 6, width: 12, height: 12)).fill()
    }
    let title = NSAttributedString(string: frame.title, attributes: [
        .font: NSFont.systemFont(ofSize: 13), .foregroundColor: color("#8b98a5")])
    title.draw(at: NSPoint(x: (width - title.size().width) / 2, y: height - bar + 9))
    for span in frame.spans {
        let x = margin + CGFloat(span.col) * cell, y = height - bar - 10 - CGFloat(span.row + 1) * line
        if let back = span.back {
            color(back).setFill()
            NSRect(x: x, y: y, width: CGFloat(span.text.count) * cell, height: line).fill()
        }
        // One character at a time, so that columns stay straight where another font steps in
        for (n, character) in span.text.enumerated() where character != " " {
            NSAttributedString(string: String(character), attributes: [
                .font: span.bold ? bold : regular, .foregroundColor: color(span.color),
            ]).draw(at: NSPoint(x: x + CGFloat(n) * cell, y: y))
        }
    }
    return context.makeImage()!
}

let out = URL(fileURLWithPath: CommandLine.arguments[2]) as CFURL
let gif = CGImageDestinationCreateWithURL(out, UTType.gif.identifier as CFString, movie.frames.count, nil)!
CGImageDestinationSetProperties(gif, [kCGImagePropertyGIFDictionary: [kCGImagePropertyGIFLoopCount: 0]] as CFDictionary)
for frame in movie.frames {
    let time = [kCGImagePropertyGIFDelayTime: frame.seconds, kCGImagePropertyGIFUnclampedDelayTime: frame.seconds]
    CGImageDestinationAddImage(gif, draw(frame), [kCGImagePropertyGIFDictionary: time] as CFDictionary)
}
guard CGImageDestinationFinalize(gif) else { fatalError("cannot write the GIF") }
