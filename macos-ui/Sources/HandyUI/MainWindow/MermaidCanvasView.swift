import SwiftUI

struct MermaidCanvasView: View {
    @Environment(\.strings) private var t
    @Environment(\.roseMotion) private var motion
    @Environment(\.rosePalette) private var palette
    let document: MermaidDocument
    var animatesFlow = true
    var viewport = MermaidViewport()

    var body: some View {
        GeometryReader { proxy in
            if document.graph.nodes.isEmpty {
                Text(t("Diagram preview unavailable"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                let layout = document.layout(in: proxy.size)
                let origin = viewport.origin(in: proxy.size)
                let edges = connections(layout: layout)
                ZStack {
                    Canvas { context, size in
                        drawGrid(in: &context, size: size, origin: origin)
                        context.translateBy(x: origin.x, y: origin.y)
                        context.scaleBy(x: viewport.zoom, y: viewport.zoom)
                        context.stroke(edges.lines, with: .color(.secondary.opacity(0.6)), lineWidth: 1.15 * layout.scale)
                    }
                    if animatesFlow && motion.enabled && !edges.lines.isEmpty {
                        TimelineView(.animation(minimumInterval: 1.0 / 24)) { tick in
                            let phase = tick.date.timeIntervalSinceReferenceDate.truncatingRemainder(dividingBy: 1.6)
                            Canvas { context, _ in
                                context.translateBy(x: origin.x, y: origin.y)
                                context.scaleBy(x: viewport.zoom, y: viewport.zoom)
                                let scale = layout.scale
                                let style = StrokeStyle(lineWidth: 1.5 * scale, lineCap: .round,
                                                        dash: [4 * scale, 12 * scale], dashPhase: -phase * 10 * scale)
                                context.stroke(edges.lines, with: .color(palette.action.opacity(0.85)), style: style)
                            }
                        }
                    }
                    Canvas { context, _ in
                        context.translateBy(x: origin.x, y: origin.y)
                        context.scaleBy(x: viewport.zoom, y: viewport.zoom)
                        context.stroke(edges.arrows, with: .color(.secondary), lineWidth: 1.2 * layout.scale)
                        for (label, position) in edges.labels {
                            context.draw(Text(verbatim: label).font(.system(size: 10 * layout.scale)), at: position)
                        }
                        drawNodes(in: &context, layout: layout)
                    }
                }
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(document.description)
            }
        }
        .background(Color.primary.opacity(0.04))
        .clipShape(RoundedRectangle(cornerRadius: 10))
    }

    private func drawGrid(in context: inout GraphicsContext, size: CGSize, origin: CGPoint) {
        let step = 18 * viewport.zoom
        let radius = min(1.75, 0.85 * viewport.zoom)
        var dots = Path()
        let left = origin.x.truncatingRemainder(dividingBy: step)
        let top = origin.y.truncatingRemainder(dividingBy: step)
        for x in stride(from: left, through: size.width, by: step) {
            for y in stride(from: top, through: size.height, by: step) {
                dots.addEllipse(in: CGRect(x: x - radius, y: y - radius, width: 2 * radius, height: 2 * radius))
            }
        }
        context.fill(dots, with: .color(.primary.opacity(palette.increasedContrast ? 0.22 : 0.12)))
    }

    private struct Connections {
        var lines = Path()
        var arrows = Path()
        var labels: [(String, CGPoint)] = []
    }

    private func connections(layout: MermaidDocument.Layout) -> Connections {
        var edges = Connections()
        let scale = layout.scale
        let horizontal = document.horizontal
        for edge in document.graph.edges {
            guard let from = layout.frames[edge.from], let to = layout.frames[edge.to] else { continue }
            let forward = horizontal ? from.midX < to.midX : from.midY < to.midY
            let start = horizontal
                ? CGPoint(x: forward ? from.maxX : from.minX, y: from.midY)
                : CGPoint(x: from.midX, y: forward ? from.maxY : from.minY)
            let end = horizontal
                ? CGPoint(x: forward ? to.minX : to.maxX, y: to.midY)
                : CGPoint(x: to.midX, y: forward ? to.minY : to.maxY)
            var path = Path()
            path.move(to: start)
            let mid = CGPoint(x: (start.x + end.x) / 2, y: (start.y + end.y) / 2)
            let direction: CGFloat = forward ? 1 : -1
            let dx = horizontal ? direction * 5 * scale : 0
            let dy = horizontal ? 0 : direction * 5 * scale
            if edge.from == edge.to {
                let bend = horizontal ? from.minY - 8 * scale : from.minX - 10 * scale
                path.addLine(to: CGPoint(x: start.x + dx, y: start.y + dy))
                path.addLine(to: horizontal ? CGPoint(x: start.x + dx, y: bend) : CGPoint(x: bend, y: start.y + dy))
                path.addLine(to: horizontal ? CGPoint(x: end.x - dx, y: bend) : CGPoint(x: bend, y: end.y - dy))
                path.addLine(to: CGPoint(x: end.x - dx, y: end.y - dy))
                path.addLine(to: end)
            } else {
                let c1 = horizontal ? CGPoint(x: mid.x, y: start.y) : CGPoint(x: start.x, y: mid.y)
                let c2 = horizontal ? CGPoint(x: mid.x, y: end.y) : CGPoint(x: end.x, y: mid.y)
                path.addCurve(to: end, control1: c1, control2: c2)
            }
            edges.lines.addPath(path)
            edges.arrows.move(to: CGPoint(x: end.x - dx - dy / 2, y: end.y - dy + dx / 2))
            edges.arrows.addLine(to: end)
            edges.arrows.addLine(to: CGPoint(x: end.x - dx + dy / 2, y: end.y - dy - dx / 2))
            if let label = edge.label, !label.isEmpty {
                let position = CGPoint(x: mid.x, y: horizontal ? mid.y - 10 * scale : mid.y)
                edges.labels.append((label, position))
            }
        }
        return edges
    }

    private func drawNodes(in context: inout GraphicsContext, layout: MermaidDocument.Layout) {
        let scale = layout.scale
        for node in document.graph.nodes {
            guard let rect = layout.frames[node.id], let role = document.roles[node.id] else { continue }
            let tint: Color = switch role {
            case .input: RoseGlass.cyan
            case .branch: RoseGlass.amber
            case .output: RoseGlass.moss
            case .process: RoseGlass.deepRose
            case .isolated: .secondary
            }
            let shape = Path(roundedRect: rect, cornerRadius: 8 * scale)
            var surface = context
            if !palette.opaque {
                surface.addFilter(.shadow(color: .black.opacity(palette.dark ? 0.35 : 0.13),
                                          radius: 3 * scale, y: 2 * scale))
            }
            surface.fill(shape, with: .color(palette.cardFill))
            context.fill(shape, with: .color(tint.opacity(0.12)))
            context.stroke(shape, with: .color(tint.opacity(0.65)), lineWidth: scale)
            let text = context.resolve(Text(verbatim: node.label).font(.system(size: 12 * scale, weight: .medium)))
            let bounds = rect.insetBy(dx: 4 * scale, dy: 2 * scale)
            let size = text.measure(in: bounds.size)
            context.draw(text, in: CGRect(x: rect.midX - size.width / 2, y: rect.midY - size.height / 2,
                                          width: size.width, height: size.height))
        }
    }
}
