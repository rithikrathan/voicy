package com.voicy.client

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTrack
import android.os.Build
import android.util.Log
import android.webkit.JavascriptInterface
import android.webkit.WebView
import com.k2fsa.sherpa.onnx.*
import kotlinx.coroutines.*
import java.io.File
import java.io.FileOutputStream

class VoicyBridge(private val context: Context, private val webView: WebView) {
    companion object {
        init {
            try {
                System.loadLibrary("app_lib")
            } catch (e: Throwable) {
                e.printStackTrace()
            }
        }
    }

    private external fun nativeInitPhonon(modelDir: String): Boolean
    private external fun nativeSynthesize(text: String, voice: String): ByteArray?

    private var recognizer: OfflineRecognizer? = null
    private val scope = CoroutineScope(Dispatchers.IO + SupervisorJob())
    private var isInitialized = false
    private var isLoading = false
    private var currentAudioTrack: AudioTrack? = null
    private var isPhononReady = false
    private val audioManager = context.getSystemService(Context.AUDIO_SERVICE) as? AudioManager
    private var audioFocusRequest: AudioFocusRequest? = null
    private var hasAudioFocus = false

    private val audioFocusListener = AudioManager.OnAudioFocusChangeListener { focusChange ->
        Log.i("VoicyAudio", "AudioFocus change: $focusChange")
    }

    @JavascriptInterface
    fun requestMediaPause() {
        try {
            if (audioManager == null) return
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                val playbackAttributes = AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_ASSISTANCE_NAVIGATION_GUIDANCE)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                    .build()
                val request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_EXCLUSIVE)
                    .setAudioAttributes(playbackAttributes)
                    .setAcceptsDelayedFocusGain(false)
                    .setOnAudioFocusChangeListener(audioFocusListener)
                    .build()
                audioFocusRequest = request
                val res = audioManager.requestAudioFocus(request)
                hasAudioFocus = (res == AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
                Log.i("VoicyAudio", "Requested transient audio focus: granted=$hasAudioFocus")
            } else {
                @Suppress("DEPRECATION")
                val res = audioManager.requestAudioFocus(
                    audioFocusListener,
                    AudioManager.STREAM_MUSIC,
                    AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_EXCLUSIVE
                )
                hasAudioFocus = (res == AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
                Log.i("VoicyAudio", "Requested legacy transient audio focus: granted=$hasAudioFocus")
            }
        } catch (e: Throwable) {
            e.printStackTrace()
        }
    }

    @JavascriptInterface
    fun abandonMediaPause() {
        try {
            if (audioManager == null) return
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                audioFocusRequest?.let {
                    audioManager.abandonAudioFocusRequest(it)
                    audioFocusRequest = null
                }
            } else {
                @Suppress("DEPRECATION")
                audioManager.abandonAudioFocus(audioFocusListener)
            }
            hasAudioFocus = false
            Log.i("VoicyAudio", "Abandoned audio focus, unpausing background media.")
        } catch (e: Throwable) {
            e.printStackTrace()
        }
    }

    private suspend fun copyAssetWithProgress(assetPath: String, outFile: File, expectedBytes: Long, progressStart: Int, progressEnd: Int) {
        if (outFile.exists() && outFile.length() >= expectedBytes && expectedBytes > 0) {
            notifyProgress(progressEnd, "Loaded " + outFile.name)
            delay(50)
            return
        }
        outFile.parentFile?.mkdirs()
        context.assets.open(assetPath).use { input ->
            FileOutputStream(outFile).use { output ->
                val buffer = ByteArray(65536)
                var bytesCopied = 0L
                var read: Int
                var lastReportedPct = -1
                while (input.read(buffer).also { read = it } >= 0) {
                    output.write(buffer, 0, read)
                    bytesCopied += read
                    if (expectedBytes > 0) {
                        val pct = progressStart + ((bytesCopied.toFloat() / expectedBytes) * (progressEnd - progressStart)).toInt()
                        if (pct != lastReportedPct) {
                            lastReportedPct = pct
                            notifyProgress(pct, "Extracting " + outFile.name)
                        }
                    }
                }
            }
        }
        notifyProgress(progressEnd, "Extracted " + outFile.name)
    }

    private fun copyAssetFile(assetPath: String, outFile: File) {
        if (outFile.exists() && outFile.length() > 0) return
        outFile.parentFile?.mkdirs()
        try {
            context.assets.open(assetPath).use { input ->
                FileOutputStream(outFile).use { output ->
                    input.copyTo(output)
                }
            }
        } catch (e: Throwable) {
            e.printStackTrace()
        }
    }

    private fun notifyProgress(percent: Int, status: String) {
        val safeStatus = status.replace("'", "\\'")
        webView.post {
            webView.evaluateJavascript("window.onVoicyModelProgress && window.onVoicyModelProgress($percent, '$safeStatus')", null)
        }
    }

    @JavascriptInterface
    fun isModelLoaded(): Boolean {
        return isInitialized
    }

    @JavascriptInterface
    fun isModelLoading(): Boolean {
        return isLoading
    }

    @JavascriptInterface
    fun loadModel() {
        if (isInitialized || isLoading) return
        isLoading = true

        scope.launch {
            try {
                notifyProgress(2, "Preparing on-device storage...")
                val sherpaDir = File(context.filesDir, "models/sherpa-onnx")
                val phononDir = File(context.filesDir, "models/phonon-31m-en")
                val phononVoicesDir = File(phononDir, "voices")
                sherpaDir.mkdirs()
                phononVoicesDir.mkdirs()

                val encoderFile = File(sherpaDir, "distil-small.en-encoder.int8.onnx")
                val decoderFile = File(sherpaDir, "distil-small.en-decoder.int8.onnx")
                val tokensFile = File(sherpaDir, "distil-small.en-tokens.txt")

                // 1. Extract Sherpa STT models (0% -> 40%)
                copyAssetWithProgress("models/sherpa-onnx/distil-small.en-tokens.txt", tokensFile, 835554L, 2, 6)
                copyAssetWithProgress("models/sherpa-onnx/distil-small.en-encoder.int8.onnx", encoderFile, 102961431L, 6, 20)
                copyAssetWithProgress("models/sherpa-onnx/distil-small.en-decoder.int8.onnx", decoderFile, 195079097L, 20, 40)

                // 2. Extract Phonon 31M TTS model and voices (40% -> 85%)
                val phononModelFile = File(phononDir, "model.q8.gguf")
                val phononConfigFile = File(phononDir, "config.json")
                val phononTokFile = File(phononDir, "tokenizer.json")
                val phononDefVoiceFile = File(phononDir, "default-voice.safetensors")

                copyAssetFile("models/phonon-31m-en/config.json", phononConfigFile)
                copyAssetFile("models/phonon-31m-en/tokenizer.json", phononTokFile)
                copyAssetFile("models/phonon-31m-en/default-voice.safetensors", phononDefVoiceFile)

                // 62MB GGUF model
                copyAssetWithProgress("models/phonon-31m-en/model.q8.gguf", phononModelFile, 65000000L, 40, 75)

                // Copy all voice files in voices/ folder
                notifyProgress(76, "Loading bundled voices...")
                val assetVoices = context.assets.list("models/phonon-31m-en/voices") ?: emptyArray()
                for (voiceFileName in assetVoices) {
                    val outVoice = File(phononVoicesDir, voiceFileName)
                    copyAssetFile("models/phonon-31m-en/voices/$voiceFileName", outVoice)
                }

                notifyProgress(85, "Initializing neural STT runtime...")
                delay(60)

                val config = OfflineRecognizerConfig(
                    featConfig = FeatureConfig(sampleRate = 16000, featureDim = 80),
                    modelConfig = OfflineModelConfig(
                        whisper = OfflineWhisperModelConfig(
                            encoder = encoderFile.absolutePath,
                            decoder = decoderFile.absolutePath,
                            language = "en",
                            task = "transcribe"
                        ),
                        tokens = tokensFile.absolutePath,
                        numThreads = 4,
                        debug = false
                    )
                )

                recognizer = OfflineRecognizer(assetManager = null, config = config)

                notifyProgress(94, "Initializing Phonon 31M TTS engine...")
                delay(60)

                isPhononReady = nativeInitPhonon(phononDir.absolutePath)
                Log.i("VoicyTest", "nativeInitPhonon result: $isPhononReady")

                isInitialized = true
                isLoading = false

                notifyProgress(100, "All on-device models ready")
                webView.post {
                    webView.evaluateJavascript("window.onVoicyModelReady && window.onVoicyModelReady('sherpa-phonon')", null)
                }
            } catch (e: Throwable) {
                e.printStackTrace()
                isLoading = false
                val msg = e.message?.replace("'", "\\'") ?: "Init error"
                webView.post {
                    webView.evaluateJavascript("window.onVoicyModelError && window.onVoicyModelError('$msg')", null)
                }
            }
        }
    }

    @JavascriptInterface
    fun speak(text: String, voiceName: String, rate: Float, pitch: Float) {
        if (text.isBlank()) return
        requestMediaPause()
        scope.launch {
            try {
                if (!isPhononReady) {
                    val phononDir = File(context.filesDir, "models/phonon-31m-en")
                    if (phononDir.exists()) {
                        isPhononReady = nativeInitPhonon(phononDir.absolutePath)
                    }
                }

                val activeVoice = if (voiceName.isBlank()) "Alba" else voiceName
                Log.i("VoicyTest", "Synthesizing with voice '$activeVoice': \"$text\"")
                val pcmBytes = nativeSynthesize(text, activeVoice)
                Log.i("VoicyTest", "nativeSynthesize produced ${pcmBytes?.size ?: 0} bytes")
                if (pcmBytes != null && pcmBytes.isNotEmpty()) {
                    playPcm(pcmBytes)
                } else {
                    abandonMediaPause()
                    webView.post {
                        webView.evaluateJavascript("window.onVoicyTtsEnd && window.onVoicyTtsEnd()", null)
                    }
                }
            } catch (e: Throwable) {
                e.printStackTrace()
                abandonMediaPause()
                webView.post {
                    webView.evaluateJavascript("window.onVoicyTtsEnd && window.onVoicyTtsEnd()", null)
                }
            }
        }
    }

    private fun playPcm(pcmBytes: ByteArray) {
        try {
            stopAudioTrack()
            val minBufSize = AudioTrack.getMinBufferSize(
                24000,
                AudioFormat.CHANNEL_OUT_MONO,
                AudioFormat.ENCODING_PCM_16BIT
            )
            val bufSize = Math.max(minBufSize, pcmBytes.size)

            val track = AudioTrack.Builder()
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                        .build()
                )
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(24000)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                        .build()
                )
                .setBufferSizeInBytes(bufSize)
                .setTransferMode(AudioTrack.MODE_STATIC)
                .build()

            currentAudioTrack = track
            track.write(pcmBytes, 0, pcmBytes.size)

            val totalFrames = pcmBytes.size / 2
            track.setNotificationMarkerPosition(totalFrames)
            track.setPlaybackPositionUpdateListener(object : AudioTrack.OnPlaybackPositionUpdateListener {
                override fun onMarkerReached(t: AudioTrack?) {
                    stopAudioTrack()
                    abandonMediaPause()
                    webView.post {
                        webView.evaluateJavascript("window.onVoicyTtsEnd && window.onVoicyTtsEnd()", null)
                    }
                }

                override fun onPeriodicNotification(t: AudioTrack?) {}
            })

            webView.post {
                webView.evaluateJavascript("window.onVoicyTtsStart && window.onVoicyTtsStart()", null)
            }
            track.play()
        } catch (e: Throwable) {
            e.printStackTrace()
            webView.post {
                webView.evaluateJavascript("window.onVoicyTtsEnd && window.onVoicyTtsEnd()", null)
            }
        }
    }

    private fun stopAudioTrack() {
        try {
            currentAudioTrack?.stop()
            currentAudioTrack?.release()
            currentAudioTrack = null
        } catch (e: Throwable) {
            e.printStackTrace()
        }
    }

    @JavascriptInterface
    fun stopSpeak() {
        stopAudioTrack()
        abandonMediaPause()
        webView.post {
            webView.evaluateJavascript("window.onVoicyTtsEnd && window.onVoicyTtsEnd()", null)
        }
    }

    @JavascriptInterface
    fun transcribeAudioBase64(base64Pcm: String, sampleRate: Int) {
        scope.launch {
            try {
                val currentRecognizer = recognizer
                if (currentRecognizer == null) {
                    webView.post {
                        webView.evaluateJavascript("window.onVoicyModelError && window.onVoicyModelError('Model not loaded yet')", null)
                    }
                    return@launch
                }

                val pcmBytes = android.util.Base64.decode(base64Pcm, android.util.Base64.DEFAULT)
                val sampleCount = pcmBytes.size / 2
                val floatSamples = FloatArray(sampleCount)
                for (i in 0 until sampleCount) {
                    val low = pcmBytes[i * 2].toInt() and 0xFF
                    val high = pcmBytes[i * 2 + 1].toInt()
                    val sample16 = (high shl 8) or low
                    floatSamples[i] = sample16.toFloat() / 32768.0f
                }

                val stream = currentRecognizer.createStream()
                stream.acceptWaveform(floatSamples, sampleRate)
                currentRecognizer.decode(stream)
                val result = currentRecognizer.getResult(stream)
                stream.release()

                val text = result.text.trim()
                val safeText = text.replace("\\", "\\\\").replace("'", "\\'").replace("\n", " ")

                webView.post {
                    webView.evaluateJavascript("window.onVoicyTranscript && window.onVoicyTranscript('$safeText')", null)
                }
            } catch (e: Throwable) {
                e.printStackTrace()
                val msg = e.message?.replace("'", "\\'") ?: "Decode error"
                webView.post {
                    webView.evaluateJavascript("window.onVoicyModelError && window.onVoicyModelError('$msg')", null)
                }
            }
        }
    }
}
