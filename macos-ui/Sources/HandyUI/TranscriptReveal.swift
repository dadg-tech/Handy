import SwiftUI

/// Partial hypotheses can revise earlier words. Preserve both unchanged ends,
/// whitespace and punctuation, and bound the animated work on long updates.
struct TranscriptReveal {
    let prefix: String
    let words: [String]
    let suffix: String

    init(previous: String, current: String) {
        let old = previous.split(whereSeparator: \.isWhitespace)
        let new = current.split(whereSeparator: \.isWhitespace)
        var first = 0
        while first < min(old.count, new.count), old[first] == new[first] { first += 1 }
        var end = new.count
        var oldEnd = old.count
        while end > first, oldEnd > first, new[end - 1] == old[oldEnd - 1] {
            end -= 1
            oldEnd -= 1
        }
        first = max(first, end - 6)
        func boundary(_ index: Int) -> String.Index {
            index < new.count ? new[index].startIndex : current.endIndex
        }
        prefix = String(current[..<boundary(first)])
        words = (first..<end).map { String(current[boundary($0)..<boundary($0 + 1)]) }
        suffix = String(current[boundary(end)...])
    }

    var duration: TimeInterval { 0.12 + Double(max(0, words.count - 1)) * 0.018 }

    var formatted: Text {
        var result = Text(verbatim: prefix)
        for (index, word) in words.enumerated() {
            let next = Text(verbatim: word).customAttribute(Arrival(index: index))
            result = Text("\(result)\(next)")
        }
        return Text("\(result)\(Text(verbatim: suffix))")
    }
}

private struct Arrival: TextAttribute {
    let index: Int
}

private struct WordRenderer: TextRenderer {
    let elapsed: TimeInterval

    func draw(layout: Text.Layout, in context: inout GraphicsContext) {
        for line in layout {
            for run in line {
                guard let arrival = run[Arrival.self] else {
                    context.draw(run)
                    continue
                }
                let progress = min(1, max(0, (elapsed - Double(arrival.index) * 0.018) / 0.12))
                let remaining = (1 - progress) * (1 - progress)
                var layer = context
                layer.opacity = 1 - remaining
                layer.translateBy(x: 0, y: remaining * 3)
                if remaining > 0.01 { layer.addFilter(.blur(radius: remaining * 3)) }
                layer.draw(run)
            }
        }
    }
}

struct LiveTranscriptText: View {
    let text: String
    let animated: Bool
    @ViewState private var previous = ""
    @ViewState private var arrival: (text: Text, start: Date)?

    var body: some View {
        Group {
            if animated, let arrival {
                TimelineView(.animation(minimumInterval: 1.0 / 60)) { tick in
                    arrival.text.textRenderer(WordRenderer(elapsed: tick.date.timeIntervalSince(arrival.start)))
                }
            } else {
                Text(verbatim: text)
            }
        }
        .accessibilityLabel(Text(verbatim: text))
        .task(id: text) {
            defer { if !Task.isCancelled { arrival = nil } }
            let old = previous
            previous = text
            guard animated else { return }
            let reveal = TranscriptReveal(previous: old, current: text)
            guard !reveal.words.isEmpty else { return }
            arrival = (reveal.formatted, .now)
            try? await Task.sleep(for: .seconds(reveal.duration))
        }
    }
}
