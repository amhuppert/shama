You are implementing Shama, a voice transcription GUI that uses OpenAI transcription APIs and Claude Code to process the transcription with configurable instructions.

Shama is an enhanced GUI version of the voice-to-text tool located at ~/github/my-ai-resources/voice-to-text.

Strictly adhere to the spec: voice-to-text-gui-spec.md

UI design:
- ./shama-handoff was exported from Claude Design. Read the README and the handoff document. Implement the UI components exactly as shown in the prototype. Follow the design system. Match the specified styles exactly.

Tech: Rust/egui

Rules:
- Prioritize type safety
- Implement using a RED/GREEN/REFACTOR workflow
- Design a testable, loosely coupled architecture using DI
- Colocate code
