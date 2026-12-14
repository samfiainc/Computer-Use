// Low-latency speech endpointing and recognition helper for skydive.
//
// Protocol (stdout, one event per line):
//   READY              microphone and recognizer are live (printed once)
//   START              voice activity began
//   PARTIAL <text>     interim transcript
//   FINAL <text>       utterance complete
//   ERROR <message>    diagnostic; the helper keeps running unless permission is missing
//
// Latency choices:
//   - One AVAudioEngine runs for the whole session; only the recognition request is replaced per
//     utterance, so there is no device restart between commands.
//   - On-device recognition when the locale supports it (no network round trip).
//   - Adaptive endpointing: after SILENCE_SECONDS of quiet the utterance is finalized. If the
//     recognizer's own final result does not arrive within FINAL_GRACE_SECONDS, the latest partial
//     is used.
//   - Optional hint words (SKYDIVE_SPEECH_HINTS, comma separated) bias recognition toward app
//     names such as "Chrome".

import AVFoundation
import Accelerate
import Foundation
import Speech

private let silenceSeconds = Double(ProcessInfo.processInfo.environment["SKYDIVE_SILENCE_MS"] ?? "")
    .map { $0 / 1000.0 } ?? 0.75
/// Pause allowed after a word that clearly continues ("open", "to", "the", ...).
private let danglingSilenceSeconds = 1.6
/// Dictation allows thinking pauses inside long sentences.
private let dictationSilenceSeconds = 1.4
/// Never end while the recognizer is still revising the transcript this recently.
private let partialQuietSeconds = 0.35
/// The recognizer's final pass includes trailing words that partials miss; wait for it.
private let finalGraceSeconds = 1.0
private let danglingWords: Set<String> = [
    "open", "up", "launch", "start", "go", "to", "the", "a", "an", "and", "or", "can", "could",
    "would", "will", "you", "please", "for", "with", "on", "in", "of", "my", "into", "search",
    "type", "click", "switch", "find", "show", "close", "quit", "is", "um", "uh", "like", "then",
    "hey", "so", "what", "what's", "how", "about", "at", "from", "new", "pull", "bring",
]
private let maxUtteranceSeconds = 20.0
private let maxDictationSeconds = 60.0

private func emit(_ kind: String, _ text: String = "") {
    if text.isEmpty {
        print(kind)
    } else {
        let singleLine = text.replacingOccurrences(of: "\n", with: " ")
        print("\(kind) \(singleLine)")
    }
    fflush(stdout)
}

private final class Transcriber: NSObject {
    private var recognizer: SFSpeechRecognizer?
    private let engine = AVAudioEngine()
    private let requestLock = NSLock()
    private var request: SFSpeechAudioBufferRecognitionRequest?
    private var tasks: [Int: SFSpeechRecognitionTask] = [:]
    private var pending: [Int: String] = [:]
    private var hints: [String] = []

    // Endpointing state, main thread only.
    private var speechStarted = false
    private var lastVoice = 0.0
    private var startedAt = 0.0
    private var lastTranscript = ""
    private var lastPartialAt = 0.0
    private var utterance = 0
    private var noiseFloor: Float = 0.004

    /// Set from stdin: "MODE dictation" or "MODE command". Applies from the next utterance.
    private var dictation = false

    /// Read mode switches from the host without blocking the run loop.
    func listenForCommands() {
        FileHandle.standardInput.readabilityHandler = { [weak self] handle in
            let data = handle.availableData
            if data.isEmpty {
                // Host closed stdin: it exited, so stop listening to the microphone too.
                exit(0)
            }
            guard let text = String(data: data, encoding: .utf8) else { return }
            for line in text.split(separator: "\n") {
                let command = line.trimmingCharacters(in: .whitespaces)
                DispatchQueue.main.async {
                    if command == "MODE dictation" {
                        self?.setDictation(true)
                    } else if command == "MODE command" {
                        self?.setDictation(false)
                    }
                }
            }
        }
    }

    private func setDictation(_ on: Bool) {
        guard dictation != on else { return }
        dictation = on
        emit("MODE", on ? "dictation" : "command")
        // Restart the idle request so punctuation and task hint take effect immediately.
        if !speechStarted && lastTranscript.isEmpty {
            tasks.removeValue(forKey: utterance)?.cancel()
            beginUtterance()
        }
    }

    func authorize() {
        if let raw = ProcessInfo.processInfo.environment["SKYDIVE_SPEECH_HINTS"] {
            hints = raw.split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) }
                .filter { !$0.isEmpty }
            if hints.count > 100 { hints = Array(hints.prefix(100)) }
        }
        SFSpeechRecognizer.requestAuthorization { [weak self] speechStatus in
            guard speechStatus == .authorized else {
                emit("ERROR", "Speech Recognition permission was not granted")
                exit(1)
            }
            AVCaptureDevice.requestAccess(for: .audio) { microphoneGranted in
                guard microphoneGranted else {
                    emit("ERROR", "Microphone permission was not granted")
                    exit(1)
                }
                DispatchQueue.main.async { self?.startEngine() }
            }
        }
    }

    private func startEngine() {
        let recognizer = SFSpeechRecognizer(locale: Locale(identifier: "en-US"))
        recognizer?.defaultTaskHint = .confirmation
        self.recognizer = recognizer
        guard let recognizer, recognizer.isAvailable else {
            emit("ERROR", "Speech recognizer is unavailable; retrying")
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) { [weak self] in self?.startEngine() }
            return
        }

        let input = engine.inputNode
        let format = input.outputFormat(forBus: 0)
        // ~21 ms buffers at 48 kHz keep endpoint detection responsive.
        input.installTap(onBus: 0, bufferSize: 1024, format: format) { [weak self] buffer, _ in
            guard let self else { return }
            self.requestLock.lock()
            self.request?.append(buffer)
            self.requestLock.unlock()
            guard let channel = buffer.floatChannelData?[0] else { return }
            var rms: Float = 0
            vDSP_rmsqv(channel, 1, &rms, vDSP_Length(buffer.frameLength))
            DispatchQueue.main.async { self.endpoint(level: rms) }
        }
        do {
            engine.prepare()
            try engine.start()
        } catch {
            emit("ERROR", "Audio engine failed: \(error.localizedDescription)")
            exit(1)
        }
        beginUtterance()
        emit("READY")
    }

    /// Start a new recognition request without touching the audio engine. Any previous request
    /// keeps finishing in the background, so no audio is dropped between utterances.
    private func beginUtterance() {
        guard let recognizer else { return }
        utterance += 1
        let current = utterance
        speechStarted = false
        lastTranscript = ""

        let request = SFSpeechAudioBufferRecognitionRequest()
        request.shouldReportPartialResults = true
        request.taskHint = dictation ? .dictation : .confirmation
        if recognizer.supportsOnDeviceRecognition {
            request.requiresOnDeviceRecognition = true
        }
        if #available(macOS 13, *) {
            request.addsPunctuation = dictation
        }
        if !hints.isEmpty {
            request.contextualStrings = hints
        }
        requestLock.lock()
        self.request = request
        requestLock.unlock()

        tasks[current] = recognizer.recognitionTask(with: request) { [weak self] result, error in
            DispatchQueue.main.async { self?.handle(result: result, error: error, utterance: current) }
        }
    }

    private func endpoint(level: Float) {
        let now = Date().timeIntervalSince1970
        // Track ambient noise so a fan or room tone does not count as speech.
        if !speechStarted {
            noiseFloor = noiseFloor * 0.97 + min(level, 0.05) * 0.03
        }
        let threshold = max(0.010, noiseFloor * 2.5)
        if level >= threshold {
            if !speechStarted {
                speechStarted = true
                startedAt = now
                emit("START")
            } else {
                learnPause(now - lastVoice)
            }
            lastVoice = now
        } else if speechStarted && now - lastVoice >= requiredSilence()
            && now - lastPartialAt >= partialQuietSeconds
        {
            finishUtterance()
            return
        }
        if speechStarted && now - startedAt >= (dictation ? maxDictationSeconds : maxUtteranceSeconds) {
            finishUtterance()
        }
    }

    // Adaptive endpointing: typical mid-sentence pause per mode (exponential moving average of
    // pauses that did not end an utterance). The endpoint waits about twice that long, so
    // someone who pauses to think gets more time and quick speakers are not kept waiting.
    private var commandPause = 0.25
    private var dictationPause = 0.45

    /// Record a pause inside an utterance (the speaker resumed after `gap` seconds of quiet).
    private func learnPause(_ gap: Double) {
        guard gap >= 0.12 && gap <= 3.0 else { return }
        if dictation {
            dictationPause = dictationPause * 0.85 + gap * 0.15
        } else {
            commandPause = commandPause * 0.85 + gap * 0.15
        }
    }

    /// How much silence ends the current utterance.
    private func requiredSilence() -> Double {
        let last = lastTranscript.lowercased().split(separator: " ").last.map(String.init) ?? ""
        let learned = (dictation ? dictationPause : commandPause) * 2.2
        var base = dictation
            ? min(max(dictationSilenceSeconds, learned), 2.8)
            : min(max(silenceSeconds, learned), 1.4)
        // A sentence that already ended with punctuation can end a little sooner.
        if dictation, let end = lastTranscript.last, ".?!".contains(end) {
            base *= 0.8
        }
        if lastTranscript.isEmpty || danglingWords.contains(last) {
            return max(danglingSilenceSeconds, base)
        }
        return base
    }

    private func finishUtterance() {
        let finished = utterance
        let text = lastTranscript
        requestLock.lock()
        request?.endAudio()
        requestLock.unlock()
        if text.isEmpty {
            // Noise, not words: discard quietly.
            tasks.removeValue(forKey: finished)?.cancel()
            beginUtterance()
            return
        }
        pending[finished] = text
        beginUtterance()
        // Do not wait long for the recognizer's final pass; the last partial is usually exact.
        DispatchQueue.main.asyncAfter(deadline: .now() + finalGraceSeconds) { [weak self] in
            self?.complete(finished, nil)
        }
    }

    /// Emit FINAL once per utterance, preferring the recognizer's final text when it is available.
    private func complete(_ id: Int, _ finalText: String?) {
        guard let partial = pending.removeValue(forKey: id) else { return }
        tasks.removeValue(forKey: id)?.cancel()
        let text = (finalText ?? partial).trimmingCharacters(in: .whitespacesAndNewlines)
        emit("FINAL", text.isEmpty ? partial : text)
    }

    private func handle(result: SFSpeechRecognitionResult?, error: Error?, utterance id: Int) {
        let text = result?.bestTranscription.formattedString
            .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if id != utterance {
            // A request that already hit its endpoint.
            if result?.isFinal == true || error != nil {
                complete(id, text.isEmpty ? nil : text)
            }
            return
        }
        if !text.isEmpty && text != lastTranscript {
            lastTranscript = text
            lastPartialAt = Date().timeIntervalSince1970
            emit("PARTIAL", text)
        }
        if result?.isFinal == true || error != nil {
            // The recognizer ended this request on its own (timeout, "no speech", final).
            tasks.removeValue(forKey: id)
            if !lastTranscript.isEmpty {
                pending[id] = lastTranscript
                complete(id, nil)
            }
            beginUtterance()
        }
    }
}

private let transcriber = Transcriber()
transcriber.listenForCommands()
transcriber.authorize()
RunLoop.main.run()
