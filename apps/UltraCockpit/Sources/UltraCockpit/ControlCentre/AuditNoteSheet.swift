import SwiftUI

/// What a note sheet asks and does.
struct AuditNoteRequest: Identifiable {
    let id: String
    let title: String
    let explanation: String
    let confirm: String
    let action: @MainActor (String) async -> ActionResult
}

/// A Touch ID action that needs a written reason. A refusal stays in the sheet, word for word.
struct AuditNoteSheet: View {
    let request: AuditNoteRequest
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var scheme
    @State private var note = ""
    @State private var failure: String?
    @State private var working = false
    @FocusState private var noteFocused: Bool

    private var trimmed: String { note.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(request.title)
                .font(CC.heading)
                .accessibilityAddTraits(.isHeader)
            CCNote(request.explanation, tone: HudInk.secondary(scheme))
            TextField("Audit note (necessary)", text: $note, axis: .vertical)
                .lineLimit(2...4)
                .textFieldStyle(.roundedBorder)
                .font(CC.body)
                .focused($noteFocused)
                .accessibilityLabel("Audit note")
                .accessibilityHint("The daemon keeps this note in its audit record.")
            if let failure {
                Text(failure)
                    .font(CC.body)
                    .foregroundStyle(HudInk.critical(scheme))
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                Spacer()
                Button("Cancel") { dismiss() }
                    .buttonStyle(CCButtonStyle())
                    .keyboardShortcut(.cancelAction)
                Button(request.confirm) {
                    working = true
                    failure = nil
                    Task {
                        let result = await request.action(trimmed)
                        working = false
                        if result.ok {
                            dismiss()
                        } else {
                            failure = result.message
                        }
                    }
                }
                .buttonStyle(CCButtonStyle(role: .focal))
                .disabled(trimmed.isEmpty || working)
                .keyboardShortcut(.return, modifiers: .command)
                .accessibilityHint("Asks for Touch ID or your password.")
            }
        }
        .padding(20)
        .frame(width: 460)
        .onAppear { noteFocused = true }
    }
}
