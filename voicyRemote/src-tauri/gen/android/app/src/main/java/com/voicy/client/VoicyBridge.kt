package com.voicy.client

import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.AudioTrack
import android.media.MediaRecorder
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import android.speech.tts.TextToSpeech
import android.speech.tts.UtteranceProgressListener
import android.speech.tts.Voice
import android.util.Base64
import android.util.Log
import android.webkit.JavascriptInterface
import android.webkit.WebView
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.security.MessageDigest
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.TimeZone
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ConcurrentLinkedQueue
import kotlin.math.sqrt

class VoicyBridge(private val context: Context, private val webView: WebView) {
    companion object {
        private const val TAG = "VoicyBridge"
        private const val PREFS_NAME = "voicy_bridge"
        private const val PREF_DATASET_ENABLED = "dataset_collection_enabled"
        private const val STT_SAMPLE_RATE = 16000
        private const val MAX_CHUNK_READ_BYTES = 65536
        private const val TTS_SYNTH_TIMEOUT_MS = 30_000L
        private const val TTS_INIT_WAIT_MS = 4_000L
        private const val TTS_WRITE_CHUNK_BYTES = 8192
        private const val LEVEL_EMIT_INTERVAL_MS = 33L
        private val VALID_SAMPLE_RATES = setOf(8000, 16000, 22050, 24000, 44100, 48000)
    }

    private data class PcmData(val pcmLe16Mono: ByteArray, val sampleRate: Int)

    private data class TtsJob(
        val requestId: String,
        val text: String,
        val rawText: String,
        val voiceName: String,
        val volumePercent: Int,
        val rate: Float,
        val pitch: Float,
        val saveToDataset: Boolean,
        @Volatile var cancelled: Boolean = false
    )

    private val scope = CoroutineScope(Dispatchers.IO + SupervisorJob())
    private val mainHandler = Handler(Looper.getMainLooper())
    private val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    private val audioManager = context.getSystemService(Context.AUDIO_SERVICE) as? AudioManager
    private var audioFocusRequest: AudioFocusRequest? = null
    private var hasAudioFocus = false

    private val audioFocusListener = AudioManager.OnAudioFocusChangeListener { focusChange ->
        Log.i("VoicyAudio", "AudioFocus change: $focusChange")
    }

    // Dataset storage & atomic index
    private val datasetLock = Any()
    private val datasetDir = File(context.filesDir, "dataset")
    private val pendingSttDir = File(datasetDir, "pending/stt")
    private val pendingTtsDir = File(datasetDir, "pending/tts")
    private val tmpDir = File(datasetDir, "tmp")
    private val indexFile = File(datasetDir, "dataset_index.json")
    private var indexEntries = mutableListOf<JSONObject>()
    private val activeDumpSampleIds = mutableSetOf<String>()

    @Volatile
    private var dumpActive = false

    @Volatile
    private var datasetCollectionEnabled = prefs.getBoolean(PREF_DATASET_ENABLED, true)

    // STT state
    private var speechRecognizer: SpeechRecognizer? = null
    private var audioRecord: AudioRecord? = null
    private var teePipeRead: ParcelFileDescriptor? = null
    private var teePipeWrite: ParcelFileDescriptor? = null
    private var teeJob: Job? = null
    private var tempSttPcmFile: File? = null
    private var sttLocale: String = Locale.getDefault().toLanguageTag()

    @Volatile
    private var sttActive = false

    @Volatile
    private var sttAborted = false

    @Volatile
    private var sttFinished = false

    @Volatile
    private var sttHasPcm = false

    @Volatile
    private var sttUsingAudioTee = false

    @Volatile
    private var sttReceivedPartialOrResult = false

    @Volatile
    private var sttRetriedWithoutTee = false

    // TTS state
    @Volatile
    private var ttsReady = false
    private val ttsInitDeferred = CompletableDeferred<Boolean>()
    private var textToSpeech: TextToSpeech? = null
    private val ttsUtteranceWaiters = ConcurrentHashMap<String, CompletableDeferred<Boolean>>()
    private val ttsQueue = ConcurrentLinkedQueue<TtsJob>()

    @Volatile
    private var activeTtsJob: TtsJob? = null
    private val ttsConsumerLock = Any()
    private var ttsConsumerJob: Job? = null

    @Volatile
    private var currentAudioTrack: AudioTrack? = null

    init {
        initDatasetStorage()
        initTextToSpeech()
    }

    private fun initDatasetStorage() {
        synchronized(datasetLock) {
            pendingSttDir.mkdirs()
            pendingTtsDir.mkdirs()
            tmpDir.mkdirs()
            cleanStaleTmpFilesLocked()
            loadIndexLocked()
        }
    }

    private fun cleanStaleTmpFilesLocked() {
        try {
            tmpDir.listFiles()?.forEach { file ->
                if (file.isFile) {
                    file.delete()
                }
            }
        } catch (e: Throwable) {
            Log.w(TAG, "Failed cleaning stale tmp files", e)
        }
    }

    private fun loadIndexLocked() {
        indexEntries.clear()
        if (!indexFile.exists()) return
        try {
            val raw = indexFile.readText(Charsets.UTF_8)
            val arr = JSONArray(raw)
            for (i in 0 until arr.length()) {
                val obj = arr.optJSONObject(i)
                if (obj != null && obj.optString("sample_id").isNotBlank()) {
                    indexEntries.add(obj)
                }
            }
        } catch (e: Throwable) {
            Log.e(TAG, "Malformed dataset_index.json; backing up and starting empty", e)
            try {
                val backup = File(datasetDir, "dataset_index.corrupt_${System.currentTimeMillis()}.json")
                indexFile.renameTo(backup)
            } catch (_: Throwable) {
            }
            indexEntries.clear()
        }
    }

    private fun saveIndexLocked() {
        val arr = JSONArray()
        for (entry in indexEntries) {
            arr.put(entry)
        }
        val bytes = arr.toString().toByteArray(Charsets.UTF_8)
        val tmp = File(datasetDir, "dataset_index.json.tmp")
        FileOutputStream(tmp).use { fos ->
            fos.write(bytes)
            fos.fd.sync()
        }
        if (!tmp.renameTo(indexFile)) {
            if (indexFile.exists()) indexFile.delete()
            tmp.renameTo(indexFile)
        }
    }

    private fun initTextToSpeech() {
        mainHandler.post {
            try {
                textToSpeech = TextToSpeech(context.applicationContext) { status ->
                    val ok = (status == TextToSpeech.SUCCESS)
                    ttsReady = ok
                    if (ok) {
                        installUtteranceListener()
                    }
                    if (!ttsInitDeferred.isCompleted) {
                        ttsInitDeferred.complete(ok)
                    }
                    Log.i(TAG, "Android TextToSpeech init status=$status ready=$ok")
                }
            } catch (e: Throwable) {
                Log.e(TAG, "Failed to initialize Android TextToSpeech", e)
                ttsReady = false
                if (!ttsInitDeferred.isCompleted) {
                    ttsInitDeferred.complete(false)
                }
            }
        }
    }

    private fun installUtteranceListener() {
        textToSpeech?.setOnUtteranceProgressListener(object : UtteranceProgressListener() {
            override fun onStart(utteranceId: String?) {}

            override fun onDone(utteranceId: String?) {
                if (utteranceId != null) {
                    ttsUtteranceWaiters.remove(utteranceId)?.complete(true)
                }
            }

            @Deprecated("Deprecated in Java")
            override fun onError(utteranceId: String?) {
                if (utteranceId != null) {
                    ttsUtteranceWaiters.remove(utteranceId)?.complete(false)
                }
            }

            override fun onError(utteranceId: String?, errorCode: Int) {
                if (utteranceId != null) {
                    ttsUtteranceWaiters.remove(utteranceId)?.complete(false)
                }
            }

            override fun onStop(utteranceId: String?, interrupted: Boolean) {
                if (utteranceId != null) {
                    ttsUtteranceWaiters.remove(utteranceId)?.complete(false)
                }
            }
        })
    }

    private fun emitJs(fnName: String, vararg args: String) {
        val joined = args.joinToString(",")
        webView.post {
            webView.evaluateJavascript("window.$fnName && window.$fnName($joined)", null)
        }
    }

    // -------------------------------------------------------------------------
    // Audio focus
    // -------------------------------------------------------------------------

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

    // -------------------------------------------------------------------------
    // Dataset collection toggle & WAV/RIFF LIST/INFO utilities
    // -------------------------------------------------------------------------

    @JavascriptInterface
    fun setDatasetCollectionEnabled(enabled: Boolean) {
        datasetCollectionEnabled = enabled
        prefs.edit().putBoolean(PREF_DATASET_ENABLED, enabled).apply()
    }

    @JavascriptInterface
    fun isDatasetCollectionEnabled(): Boolean = datasetCollectionEnabled

    private fun sha256Hex(bytes: ByteArray): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(bytes)
        val sb = StringBuilder(digest.size * 2)
        for (b in digest) {
            sb.append(String.format(Locale.US, "%02x", b.toInt() and 0xFF))
        }
        return sb.toString()
    }

    private fun sha256HexFile(file: File): String {
        val md = MessageDigest.getInstance("SHA-256")
        val buf = ByteArray(16384)
        FileInputStream(file).use { fis ->
            while (true) {
                val read = fis.read(buf)
                if (read <= 0) break
                md.update(buf, 0, read)
            }
        }
        val digest = md.digest()
        val sb = StringBuilder(digest.size * 2)
        for (b in digest) {
            sb.append(String.format(Locale.US, "%02x", b.toInt() and 0xFF))
        }
        return sb.toString()
    }

    private fun isoUtcNow(): String {
        val fmt = SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ss'Z'", Locale.US)
        fmt.timeZone = TimeZone.getTimeZone("UTC")
        return fmt.format(Date())
    }

    private fun durationMsFor(pcmBytes: Int, sampleRate: Int): Long {
        if (sampleRate <= 0) return 0L
        return (pcmBytes / 2L) * 1000L / sampleRate.toLong()
    }

    private fun writeU32Le(out: ByteArrayOutputStream, value: Int) {
        out.write(value and 0xFF)
        out.write((value ushr 8) and 0xFF)
        out.write((value ushr 16) and 0xFF)
        out.write((value ushr 24) and 0xFF)
    }

    private fun writeU16Le(out: ByteArrayOutputStream, value: Int) {
        out.write(value and 0xFF)
        out.write((value ushr 8) and 0xFF)
    }

    private fun writeInfoSubchunk(out: ByteArrayOutputStream, tag: String, value: String) {
        val utf8 = value.toByteArray(Charsets.UTF_8)
        val fieldLen = utf8.size + 1 // includes NUL terminator, excludes pad byte
        out.write(tag.toByteArray(Charsets.US_ASCII), 0, 4)
        writeU32Le(out, fieldLen)
        out.write(utf8)
        out.write(0) // NUL terminator
        if (fieldLen and 1 != 0) {
            out.write(0) // even-byte RIFF pad
        }
    }

    private fun packWavWithInfo(
        pcm: ByteArray,
        sampleRate: Int,
        inam: String,
        iart: String,
        icrd: String,
        icmtJson: String
    ): ByteArray {
        val infoContent = ByteArrayOutputStream()
        infoContent.write("INFO".toByteArray(Charsets.US_ASCII))
        writeInfoSubchunk(infoContent, "INAM", inam)
        writeInfoSubchunk(infoContent, "IART", iart)
        writeInfoSubchunk(infoContent, "ICRD", icrd)
        writeInfoSubchunk(infoContent, "ICMT", icmtJson)
        val listPayload = infoContent.toByteArray()

        val pcmPaddedLen = if (pcm.size and 1 != 0) pcm.size + 1 else pcm.size
        val riffPayloadSize = 4 + (8 + 16) + (8 + pcmPaddedLen) + (8 + listPayload.size)

        val out = ByteArrayOutputStream(8 + riffPayloadSize)
        out.write("RIFF".toByteArray(Charsets.US_ASCII))
        writeU32Le(out, riffPayloadSize)
        out.write("WAVE".toByteArray(Charsets.US_ASCII))

        // fmt chunk
        out.write("fmt ".toByteArray(Charsets.US_ASCII))
        writeU32Le(out, 16)
        writeU16Le(out, 1) // PCM
        writeU16Le(out, 1) // mono
        writeU32Le(out, sampleRate)
        writeU32Le(out, sampleRate * 2) // byteRate
        writeU16Le(out, 2) // blockAlign
        writeU16Le(out, 16) // bitsPerSample

        // data chunk
        out.write("data".toByteArray(Charsets.US_ASCII))
        writeU32Le(out, pcm.size)
        out.write(pcm)
        if (pcm.size and 1 != 0) {
            out.write(0)
        }

        // LIST/INFO chunk
        out.write("LIST".toByteArray(Charsets.US_ASCII))
        writeU32Le(out, listPayload.size)
        out.write(listPayload)

        return out.toByteArray()
    }

    private fun parseAndNormalizeWav(wavFile: File): PcmData? {
        return try {
            val bytes = wavFile.readBytes()
            if (bytes.size < 44) return null
            val riff = String(bytes, 0, 4, Charsets.US_ASCII)
            val wave = String(bytes, 8, 4, Charsets.US_ASCII)
            if (riff != "RIFF" || wave != "WAVE") return null

            val bb = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
            var audioFormat = 0
            var channels = 0
            var sampleRate = 0
            var bitsPerSample = 0
            var hasFmt = false
            var dataOffset = -1
            var dataLength = 0

            var pos = 12
            while (pos + 8 <= bytes.size) {
                val chunkId = String(bytes, pos, 4, Charsets.US_ASCII)
                val chunkSize = bb.getInt(pos + 4)
                if (chunkSize < 0) return null
                val payloadStart = pos + 8
                val safeEnd = (payloadStart.toLong() + chunkSize.toLong()).coerceAtMost(bytes.size.toLong()).toInt()
                when (chunkId) {
                    "fmt " -> {
                        if (safeEnd - payloadStart >= 16) {
                            audioFormat = bb.getShort(payloadStart).toInt() and 0xFFFF
                            channels = bb.getShort(payloadStart + 2).toInt() and 0xFFFF
                            sampleRate = bb.getInt(payloadStart + 4)
                            bitsPerSample = bb.getShort(payloadStart + 14).toInt() and 0xFFFF
                            hasFmt = true
                        }
                    }
                    "data" -> {
                        dataOffset = payloadStart
                        dataLength = safeEnd - payloadStart
                    }
                }
                val padded = if (chunkSize and 1 != 0) chunkSize + 1 else chunkSize
                val nextPos = payloadStart.toLong() + padded.toLong()
                if (nextPos <= pos || nextPos > Int.MAX_VALUE) break
                pos = nextPos.toInt()
            }

            if (!hasFmt || dataOffset < 0 || dataLength <= 0 || channels <= 0) return null
            if (sampleRate !in VALID_SAMPLE_RATES) return null

            val bytesPerSample = when {
                audioFormat == 1 && bitsPerSample == 8 -> 1
                audioFormat == 1 && bitsPerSample == 16 -> 2
                audioFormat == 1 && bitsPerSample == 24 -> 3
                audioFormat == 3 && bitsPerSample == 32 -> 4
                else -> return null
            }

            val frameSize = bytesPerSample * channels
            if (frameSize <= 0) return null
            val frameCount = dataLength / frameSize
            if (frameCount <= 0) return null

            if (audioFormat == 1 && bitsPerSample == 16 && channels == 1) {
                val pcm = bytes.copyOfRange(dataOffset, dataOffset + frameCount * 2)
                return PcmData(pcm, sampleRate)
            }

            val out = ByteArray(frameCount * 2)
            val outBb = ByteBuffer.wrap(out).order(ByteOrder.LITTLE_ENDIAN)

            for (f in 0 until frameCount) {
                var sum = 0
                val frameBase = dataOffset + f * frameSize
                for (c in 0 until channels) {
                    val sampleOffset = frameBase + c * bytesPerSample
                    val sample16 = when {
                        audioFormat == 1 && bitsPerSample == 8 -> {
                            val u = bytes[sampleOffset].toInt() and 0xFF
                            (u - 128) shl 8
                        }
                        audioFormat == 1 && bitsPerSample == 16 -> {
                            bb.getShort(sampleOffset).toInt()
                        }
                        audioFormat == 1 && bitsPerSample == 24 -> {
                            val b1 = bytes[sampleOffset + 1].toInt() and 0xFF
                            val b2 = bytes[sampleOffset + 2].toInt()
                            (b2 shl 8) or b1
                        }
                        audioFormat == 3 && bitsPerSample == 32 -> {
                            val fl = bb.getFloat(sampleOffset).coerceIn(-1f, 1f)
                            (fl * 32767f).toInt().coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt())
                        }
                        else -> 0
                    }
                    sum += sample16
                }
                val mono = (sum / channels).coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()).toShort()
                outBb.putShort(f * 2, mono)
            }

            PcmData(out, sampleRate)
        } catch (e: Throwable) {
            Log.e(TAG, "parseAndNormalizeWav failed for ${wavFile.name}", e)
            null
        }
    }

    private fun buildIcmtJson(
        sampleId: String,
        sourceTag: String,
        createdAt: String,
        rawText: String,
        finalText: String,
        locale: String,
        voice: String?,
        engine: String?,
        target: String?,
        sessionId: String?,
        sampleRate: Int,
        durationMs: Long,
        pcmSha256: String,
        preprocessed: Boolean
    ): String {
        val obj = JSONObject()
        obj.put("schema_version", 1)
        obj.put("sample_id", sampleId)
        obj.put("source", sourceTag)
        obj.put("created_at", createdAt)
        obj.put("raw_text", rawText)
        obj.put("final_text", finalText)
        obj.put("locale", locale)
        obj.put("voice", if (voice.isNullOrBlank()) JSONObject.NULL else voice)
        obj.put("engine", if (engine.isNullOrBlank()) JSONObject.NULL else engine)
        obj.put("target", if (target.isNullOrBlank()) JSONObject.NULL else target)
        obj.put("session_id", if (sessionId.isNullOrBlank()) JSONObject.NULL else sessionId)
        obj.put("sample_rate", sampleRate)
        obj.put("channels", 1)
        obj.put("bits_per_sample", 16)
        obj.put("duration_ms", durationMs)
        obj.put("pcm_sha256", pcmSha256)
        obj.put("preprocessed", preprocessed)
        return obj.toString()
    }

    private fun saveSampleLocked(
        source: String,
        pcm: ByteArray,
        sampleRate: Int,
        rawText: String,
        finalText: String,
        locale: String,
        voice: String?,
        engine: String?,
        target: String?,
        sessionId: String?,
        preprocessed: Boolean
    ): String? {
        if (pcm.isEmpty() || sampleRate !in VALID_SAMPLE_RATES) return null
        val sourceTag = if (source == "tts") "client_tts" else "client_stt"
        val sampleId = UUID.randomUUID().toString()
        val createdAt = isoUtcNow()
        val pcmSha256 = sha256Hex(pcm)
        val durationMs = durationMsFor(pcm.size, sampleRate)
        val icmtJson = buildIcmtJson(
            sampleId = sampleId,
            sourceTag = sourceTag,
            createdAt = createdAt,
            rawText = rawText,
            finalText = finalText,
            locale = locale,
            voice = voice,
            engine = engine,
            target = target,
            sessionId = sessionId,
            sampleRate = sampleRate,
            durationMs = durationMs,
            pcmSha256 = pcmSha256,
            preprocessed = preprocessed
        )

        val wavBytes = packWavWithInfo(
            pcm = pcm,
            sampleRate = sampleRate,
            inam = finalText,
            iart = sourceTag,
            icrd = createdAt,
            icmtJson = icmtJson
        )
        val fileSha256 = sha256Hex(wavBytes)

        val dir = if (source == "tts") pendingTtsDir else pendingSttDir
        dir.mkdirs()
        val relPath = "pending/$source/$sampleId.wav"
        val destFile = File(datasetDir, relPath)
        val tmpFile = File(dir, "$sampleId.wav.tmp")

        return try {
            FileOutputStream(tmpFile).use { fos ->
                fos.write(wavBytes)
                fos.fd.sync()
            }
            if (!tmpFile.renameTo(destFile)) {
                if (destFile.exists()) destFile.delete()
                if (!tmpFile.renameTo(destFile)) {
                    tmpFile.delete()
                    return null
                }
            }

            val entry = JSONObject().apply {
                put("sample_id", sampleId)
                put("source", source)
                put("rel_path", relPath)
                put("size_bytes", wavBytes.size.toLong())
                put("file_sha256", fileSha256)
                put("sample_rate", sampleRate)
                put("duration_ms", durationMs)
                put("created_at", createdAt)
                put("raw_text", rawText)
                put("final_text", finalText)
                put("locale", locale)
                put("voice", if (voice.isNullOrBlank()) JSONObject.NULL else voice)
                put("engine", if (engine.isNullOrBlank()) JSONObject.NULL else engine)
                put("target", if (target.isNullOrBlank()) JSONObject.NULL else target)
                put("session_id", if (sessionId.isNullOrBlank()) JSONObject.NULL else sessionId)
                put("pcm_sha256", pcmSha256)
                put("preprocessed", preprocessed)
            }
            indexEntries.add(entry)
            saveIndexLocked()
            sampleId
        } catch (e: Throwable) {
            Log.e(TAG, "Failed saving sample $sampleId", e)
            tmpFile.delete()
            null
        }
    }

    @JavascriptInterface
    fun updateSttSampleMetadata(sampleId: String, finalText: String, target: String): Boolean {
        if (sampleId.isBlank()) return false
        synchronized(datasetLock) {
            if (activeDumpSampleIds.contains(sampleId)) return false
            val idx = indexEntries.indexOfFirst { it.optString("sample_id") == sampleId }
            if (idx < 0) return false
            val entry = indexEntries[idx]
            if (entry.optString("source") != "stt") return false

            val relPath = entry.optString("rel_path")
            val wavFile = File(datasetDir, relPath)
            if (!wavFile.exists()) return false

            val pcmData = parseAndNormalizeWav(wavFile) ?: return false
            val cleanTarget = target.trim().ifBlank { null }
            val createdAt = entry.optString("created_at", isoUtcNow())
            val rawText = entry.optString("raw_text", finalText)
            val locale = entry.optString("locale", Locale.getDefault().toLanguageTag())
            val voice = if (entry.isNull("voice")) null else entry.optString("voice").ifBlank { null }
            val engine = if (entry.isNull("engine")) null else entry.optString("engine").ifBlank { null }
            val sessionId = if (entry.isNull("session_id")) null else entry.optString("session_id").ifBlank { null }
            val preprocessed = entry.optBoolean("preprocessed", false)
            val pcmSha256 = sha256Hex(pcmData.pcmLe16Mono)
            val durationMs = durationMsFor(pcmData.pcmLe16Mono.size, pcmData.sampleRate)

            val icmtJson = buildIcmtJson(
                sampleId = sampleId,
                sourceTag = "client_stt",
                createdAt = createdAt,
                rawText = rawText,
                finalText = finalText,
                locale = locale,
                voice = voice,
                engine = engine,
                target = cleanTarget,
                sessionId = sessionId,
                sampleRate = pcmData.sampleRate,
                durationMs = durationMs,
                pcmSha256 = pcmSha256,
                preprocessed = preprocessed
            )

            val repacked = packWavWithInfo(
                pcm = pcmData.pcmLe16Mono,
                sampleRate = pcmData.sampleRate,
                inam = finalText,
                iart = "client_stt",
                icrd = createdAt,
                icmtJson = icmtJson
            )
            val fileSha256 = sha256Hex(repacked)
            val tmpFile = File(wavFile.parentFile ?: pendingSttDir, "$sampleId.wav.tmp")
            return try {
                FileOutputStream(tmpFile).use { fos ->
                    fos.write(repacked)
                    fos.fd.sync()
                }
                if (!tmpFile.renameTo(wavFile)) {
                    if (wavFile.exists()) wavFile.delete()
                    if (!tmpFile.renameTo(wavFile)) {
                        tmpFile.delete()
                        return false
                    }
                }
                entry.put("final_text", finalText)
                entry.put("target", cleanTarget ?: JSONObject.NULL)
                entry.put("size_bytes", repacked.size.toLong())
                entry.put("file_sha256", fileSha256)
                entry.put("pcm_sha256", pcmSha256)
                entry.put("duration_ms", durationMs)
                saveIndexLocked()
                true
            } catch (e: Throwable) {
                Log.e(TAG, "updateSttSampleMetadata failed for $sampleId", e)
                tmpFile.delete()
                false
            }
        }
    }

    @JavascriptInterface
    fun getDatasetStats(): String {
        synchronized(datasetLock) {
            var sttCount = 0
            var ttsCount = 0
            var totalBytes = 0L
            for (entry in indexEntries) {
                when (entry.optString("source")) {
                    "stt" -> sttCount++
                    "tts" -> ttsCount++
                }
                totalBytes += entry.optLong("size_bytes", 0L)
            }
            return JSONObject().apply {
                put("stt_count", sttCount)
                put("tts_count", ttsCount)
                put("total_count", sttCount + ttsCount)
                put("total_bytes", totalBytes)
                put("collection_enabled", datasetCollectionEnabled)
            }.toString()
        }
    }

    @JavascriptInterface
    fun listPendingSamples(): String {
        synchronized(datasetLock) {
            val sorted = indexEntries.sortedBy { it.optString("created_at") }
            val arr = JSONArray()
            for (entry in sorted) {
                val sampleId = entry.optString("sample_id")
                val relPath = entry.optString("rel_path")
                val file = File(datasetDir, relPath)
                if (!file.exists()) continue
                arr.put(JSONObject().apply {
                    put("sample_id", sampleId)
                    put("source", entry.optString("source"))
                    put("filename", file.name)
                    put("size_bytes", entry.optLong("size_bytes", file.length()))
                    put("file_sha256", entry.optString("file_sha256"))
                    put("sample_rate", entry.optInt("sample_rate", 16000))
                    put("duration_ms", entry.optLong("duration_ms", 0L))
                    put("created_at", entry.optString("created_at"))
                })
            }
            return arr.toString()
        }
    }

    @JavascriptInterface
    fun readSampleChunkBase64(sampleId: String, offsetBytes: Long, maxBytes: Int): String {
        if (sampleId.isBlank() || offsetBytes < 0L) return ""
        val clampedMax = maxBytes.coerceIn(1, MAX_CHUNK_READ_BYTES)
        val file = synchronized(datasetLock) {
            val entry = indexEntries.firstOrNull { it.optString("sample_id") == sampleId } ?: return ""
            File(datasetDir, entry.optString("rel_path"))
        }
        if (!file.exists()) return ""
        return try {
            RandomAccessFile(file, "r").use { raf ->
                if (offsetBytes >= raf.length()) return ""
                raf.seek(offsetBytes)
                val buf = ByteArray(clampedMax)
                val read = raf.read(buf)
                if (read <= 0) "" else Base64.encodeToString(buf, 0, read, Base64.NO_WRAP)
            }
        } catch (e: Throwable) {
            Log.e(TAG, "readSampleChunkBase64 failed for $sampleId", e)
            ""
        }
    }

    @JavascriptInterface
    fun setDumpActive(active: Boolean) {
        synchronized(datasetLock) {
            dumpActive = active
            if (!active) {
                activeDumpSampleIds.clear()
            }
        }
    }

    @JavascriptInterface
    fun markDumpSamplesActive(idsJson: String) {
        synchronized(datasetLock) {
            dumpActive = true
            try {
                val arr = JSONArray(idsJson)
                for (i in 0 until arr.length()) {
                    val id = arr.optString(i)
                    if (id.isNotBlank()) activeDumpSampleIds.add(id)
                }
            } catch (e: Throwable) {
                Log.w(TAG, "markDumpSamplesActive parse error", e)
            }
        }
    }

    @JavascriptInterface
    fun clearDumpSamplesActive() {
        synchronized(datasetLock) {
            dumpActive = false
            activeDumpSampleIds.clear()
        }
    }

    @JavascriptInterface
    fun verifyAndDeleteSamples(verifiedJson: String): String {
        var deletedCount = 0
        var skippedCount = 0
        synchronized(datasetLock) {
            try {
                val arr = JSONArray(verifiedJson)
                val toRemoveIds = mutableSetOf<String>()
                for (i in 0 until arr.length()) {
                    val item = arr.optJSONObject(i) ?: continue
                    val sampleId = item.optString("sample_id")
                    val fileSha256 = item.optString("file_sha256")
                    val status = item.optString("status")

                    if (status != "committed" && status != "already_exists_verified") {
                        skippedCount++
                        continue
                    }

                    val entry = indexEntries.firstOrNull { it.optString("sample_id") == sampleId }
                    if (entry == null || fileSha256.isBlank()) {
                        skippedCount++
                        continue
                    }

                    val expectedSha = entry.optString("file_sha256")
                    if (!expectedSha.equals(fileSha256, ignoreCase = true)) {
                        skippedCount++
                        continue
                    }

                    val file = File(datasetDir, entry.optString("rel_path"))
                    if (file.exists()) {
                        file.delete()
                    }
                    toRemoveIds.add(sampleId)
                    activeDumpSampleIds.remove(sampleId)
                    deletedCount++
                }

                if (toRemoveIds.isNotEmpty()) {
                    indexEntries.removeAll { toRemoveIds.contains(it.optString("sample_id")) }
                    saveIndexLocked()
                }
            } catch (e: Throwable) {
                Log.e(TAG, "verifyAndDeleteSamples failed", e)
            }
        }
        if (deletedCount > 0) {
            emitJs("onVoicyDatasetChanged")
        }
        return JSONObject().apply {
            put("deleted_count", deletedCount)
            put("skipped_count", skippedCount)
        }.toString()
    }

    // -------------------------------------------------------------------------
    // Android SpeechRecognizer STT
    // -------------------------------------------------------------------------

    @JavascriptInterface
    fun isSttAvailable(): Boolean = try {
        SpeechRecognizer.isRecognitionAvailable(context)
    } catch (_: Throwable) {
        false
    }

    private fun resolveSttPackageName(): String? {
        return try {
            val intent = Intent("android.speech.RecognitionService")
            val matches = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                context.packageManager.queryIntentServices(
                    intent,
                    PackageManager.ResolveInfoFlags.of(0L)
                )
            } else {
                @Suppress("DEPRECATION")
                context.packageManager.queryIntentServices(intent, 0)
            }
            matches.firstOrNull()?.serviceInfo?.packageName
        } catch (_: Throwable) {
            null
        }
    }

    private fun sttErrorMessage(error: Int): String = when (error) {
        SpeechRecognizer.ERROR_AUDIO -> "Audio recording error"
        SpeechRecognizer.ERROR_CLIENT -> "Client error"
        SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS -> "Microphone permission required"
        SpeechRecognizer.ERROR_NETWORK -> "Network error"
        SpeechRecognizer.ERROR_NETWORK_TIMEOUT -> "Network timeout"
        SpeechRecognizer.ERROR_NO_MATCH -> "No speech matched"
        SpeechRecognizer.ERROR_RECOGNIZER_BUSY -> "Recognizer busy"
        SpeechRecognizer.ERROR_SERVER -> "Recognizer server error"
        SpeechRecognizer.ERROR_SPEECH_TIMEOUT -> "No speech detected"
        else -> "Recognition error ($error)"
    }

    @JavascriptInterface
    fun startStt(language: String) {
        sttLocale = language.ifBlank { Locale.getDefault().toLanguageTag() }
        mainHandler.post {
            if (sttActive) {
                Log.w(TAG, "startStt ignored: session already active")
                return@post
            }
            if (!isSttAvailable()) {
                emitJs("onVoicySttError", JSONObject.quote("Android SpeechRecognizer unavailable"))
                return@post
            }

            cleanupSttResourcesMain(cancelRecognizer = true, deleteTempFile = true)

            sttAborted = false
            sttActive = true
            sttFinished = false
            sttHasPcm = false
            sttUsingAudioTee = false
            sttReceivedPartialOrResult = false
            sttRetriedWithoutTee = false

            requestMediaPause()

            tmpDir.mkdirs()
            tempSttPcmFile = File(tmpDir, "stt_${System.currentTimeMillis()}.pcm")

            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                val startedTee = startSttWithAudioTee(sttLocale)
                if (!startedTee) {
                    cleanupAudioTee()
                    sttHasPcm = false
                    tempSttPcmFile?.delete()
                    startSttPlain(sttLocale)
                }
            } else {
                startSttPlain(sttLocale)
            }
        }
    }

    @SuppressLint("MissingPermission")
    private fun startSttWithAudioTee(locale: String): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return false
        return try {
            val minBuf = AudioRecord.getMinBufferSize(
                STT_SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT
            )
            if (minBuf <= 0) return false
            val bufSize = (minBuf * 2).coerceAtLeast(6400)
            val recorder = AudioRecord(
                MediaRecorder.AudioSource.VOICE_RECOGNITION,
                STT_SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT,
                bufSize
            )
            if (recorder.state != AudioRecord.STATE_INITIALIZED) {
                recorder.release()
                return false
            }

            val pipe = ParcelFileDescriptor.createPipe()
            val readFd = pipe[0]
            val writeFd = pipe[1]

            audioRecord = recorder
            teePipeRead = readFd
            teePipeWrite = writeFd
            sttUsingAudioTee = true

            val recognizer = ensureSpeechRecognizer()
            val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).apply {
                putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
                putExtra(RecognizerIntent.EXTRA_LANGUAGE, locale)
                putExtra(RecognizerIntent.EXTRA_PARTIAL_RESULTS, true)
                putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE, readFd)
                putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE_CHANNEL_COUNT, 1)
                putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE_ENCODING, AudioFormat.ENCODING_PCM_16BIT)
                putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE_SAMPLING_RATE, STT_SAMPLE_RATE)
            }

            recorder.startRecording()
            recognizer.startListening(intent)

            val pcmOutFile = tempSttPcmFile
            val collectNow = datasetCollectionEnabled
            sttHasPcm = collectNow && pcmOutFile != null

            teeJob = scope.launch {
                val buffer = ByteArray(1024)
                var lastLevelMs = 0L
                val pipeOut = ParcelFileDescriptor.AutoCloseOutputStream(writeFd)
                var fileOut: FileOutputStream? = null
                try {
                    if (collectNow && pcmOutFile != null) {
                        fileOut = FileOutputStream(pcmOutFile)
                    }
                    while (sttActive && !sttAborted) {
                        val read = recorder.read(buffer, 0, buffer.size)
                        if (read > 0) {
                            pipeOut.write(buffer, 0, read)
                            fileOut?.write(buffer, 0, read)

                            val now = System.currentTimeMillis()
                            if (now - lastLevelMs >= LEVEL_EMIT_INTERVAL_MS) {
                                lastLevelMs = now
                                val rms = computePcm16Rms(buffer, read)
                                emitJs("onVoicySttLevel", rms.toString())
                            }
                        } else if (read < 0) {
                            break
                        }
                    }
                } catch (e: Throwable) {
                    if (sttActive && !sttAborted) {
                        Log.w(TAG, "Audio tee stream ended: ${e.message}")
                    }
                } finally {
                    try {
                        fileOut?.flush()
                        fileOut?.close()
                    } catch (_: Throwable) {
                    }
                    try {
                        pipeOut.flush()
                        pipeOut.close()
                    } catch (_: Throwable) {
                    }
                    teePipeWrite = null
                }
            }

            true
        } catch (e: Throwable) {
            Log.w(TAG, "startSttWithAudioTee failed, will fall back", e)
            false
        }
    }

    private fun startSttPlain(locale: String) {
        try {
            sttUsingAudioTee = false
            sttHasPcm = false
            val recognizer = ensureSpeechRecognizer()
            val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).apply {
                putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
                putExtra(RecognizerIntent.EXTRA_LANGUAGE, locale)
                putExtra(RecognizerIntent.EXTRA_PARTIAL_RESULTS, true)
            }
            recognizer.startListening(intent)
        } catch (e: Throwable) {
            sttActive = false
            sttFinished = true
            abandonMediaPause()
            emitJs("onVoicySttError", JSONObject.quote(e.message ?: "Failed to start SpeechRecognizer"))
        }
    }

    private fun computePcm16Rms(buffer: ByteArray, length: Int): Float {
        val sampleCount = length / 2
        if (sampleCount <= 0) return 0f
        var sumSq = 0.0
        var i = 0
        while (i + 1 < length) {
            val lo = buffer[i].toInt() and 0xFF
            val hi = buffer[i + 1].toInt()
            val s = ((hi shl 8) or lo).toShort().toDouble() / 32768.0
            sumSq += s * s
            i += 2
        }
        return (sqrt(sumSq / sampleCount) * 3.2).toFloat().coerceIn(0f, 1f)
    }

    private fun ensureSpeechRecognizer(): SpeechRecognizer {
        speechRecognizer?.let { return it }
        val sr = SpeechRecognizer.createSpeechRecognizer(context)
        sr.setRecognitionListener(object : RecognitionListener {
            override fun onReadyForSpeech(params: Bundle?) {}
            override fun onBeginningOfSpeech() {}

            override fun onRmsChanged(rmsdB: Float) {
                if (!sttUsingAudioTee && sttActive) {
                    val norm = ((rmsdB + 2f) / 12f).coerceIn(0f, 1f)
                    emitJs("onVoicySttLevel", norm.toString())
                }
            }

            override fun onBufferReceived(buffer: ByteArray?) {}
            override fun onEndOfSpeech() {}

            override fun onError(error: Int) {
                if (sttFinished || sttAborted) return

                if (sttUsingAudioTee &&
                    !sttRetriedWithoutTee &&
                    !sttReceivedPartialOrResult &&
                    (error == SpeechRecognizer.ERROR_AUDIO || error == SpeechRecognizer.ERROR_CLIENT)
                ) {
                    Log.w(TAG, "Audio tee failed early (error=$error); retrying plain SpeechRecognizer")
                    sttRetriedWithoutTee = true
                    cleanupAudioTee()
                    sttHasPcm = false
                    tempSttPcmFile?.delete()
                    tempSttPcmFile = null
                    try {
                        speechRecognizer?.cancel()
                    } catch (_: Throwable) {
                    }
                    startSttPlain(sttLocale)
                    return
                }

                sttFinished = true
                sttActive = false
                cleanupAudioTee()
                tempSttPcmFile?.delete()
                tempSttPcmFile = null
                abandonMediaPause()
                emitJs("onVoicySttLevel", "0")
                emitJs("onVoicySttError", JSONObject.quote(sttErrorMessage(error)))
            }

            override fun onResults(results: Bundle?) {
                if (sttFinished) return
                sttFinished = true
                sttActive = false

                val matches = results?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)
                val text = matches?.firstOrNull { !it.isNullOrBlank() }?.trim().orEmpty()
                if (text.isNotEmpty()) sttReceivedPartialOrResult = true

                val pcmFile = tempSttPcmFile
                val shouldSave = !sttAborted && datasetCollectionEnabled && sttHasPcm && text.isNotBlank() && pcmFile != null && pcmFile.exists() && pcmFile.length() > 0L
                val localeSnapshot = sttLocale

                cleanupAudioTee()
                abandonMediaPause()
                emitJs("onVoicySttLevel", "0")

                if (shouldSave && pcmFile != null) {
                    scope.launch {
                        val savedId = try {
                            val pcmBytes = pcmFile.readBytes()
                            val enginePkg = resolveSttPackageName()
                            synchronized(datasetLock) {
                                saveSampleLocked(
                                    source = "stt",
                                    pcm = pcmBytes,
                                    sampleRate = STT_SAMPLE_RATE,
                                    rawText = text,
                                    finalText = text,
                                    locale = localeSnapshot,
                                    voice = null,
                                    engine = enginePkg,
                                    target = null,
                                    sessionId = null,
                                    preprocessed = false
                                )
                            }
                        } catch (e: Throwable) {
                            Log.e(TAG, "Failed persisting STT sample", e)
                            null
                        } finally {
                            pcmFile.delete()
                            tempSttPcmFile = null
                        }
                        if (savedId != null) {
                            emitJs("onVoicyDatasetChanged")
                        }
                        emitJs(
                            "onVoicySttFinal",
                            JSONObject.quote(savedId ?: ""),
                            JSONObject.quote(text),
                            if (savedId != null) "true" else "false"
                        )
                    }
                } else {
                    pcmFile?.delete()
                    tempSttPcmFile = null
                    emitJs("onVoicySttFinal", JSONObject.quote(""), JSONObject.quote(text), "false")
                }
            }

            override fun onPartialResults(partialResults: Bundle?) {
                if (sttAborted || sttFinished) return
                val matches = partialResults?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)
                val partial = matches?.firstOrNull { !it.isNullOrBlank() }?.trim().orEmpty()
                if (partial.isNotEmpty()) {
                    sttReceivedPartialOrResult = true
                    emitJs("onVoicySttPartial", JSONObject.quote(partial))
                }
            }

            override fun onEvent(eventType: Int, params: Bundle?) {}
        })
        speechRecognizer = sr
        return sr
    }

    private fun cleanupAudioTee() {
        try {
            audioRecord?.stop()
        } catch (_: Throwable) {
        }
        try {
            audioRecord?.release()
        } catch (_: Throwable) {
        }
        audioRecord = null

        try {
            teePipeWrite?.close()
        } catch (_: Throwable) {
        }
        teePipeWrite = null

        try {
            teePipeRead?.close()
        } catch (_: Throwable) {
        }
        teePipeRead = null

        teeJob?.cancel()
        teeJob = null
    }

    private fun cleanupSttResourcesMain(cancelRecognizer: Boolean, deleteTempFile: Boolean) {
        cleanupAudioTee()
        if (cancelRecognizer) {
            try {
                speechRecognizer?.cancel()
            } catch (_: Throwable) {
            }
        }
        if (deleteTempFile) {
            tempSttPcmFile?.delete()
            tempSttPcmFile = null
        }
    }

    @JavascriptInterface
    fun stopStt() {
        sttActive = false
        try {
            audioRecord?.stop()
        } catch (_: Throwable) {
        }
        try {
            audioRecord?.release()
        } catch (_: Throwable) {
        }
        audioRecord = null
        try {
            teePipeWrite?.close()
        } catch (_: Throwable) {
        }
        teePipeWrite = null

        mainHandler.post {
            try {
                speechRecognizer?.stopListening()
            } catch (e: Throwable) {
                Log.w(TAG, "stopListening failed", e)
            }
        }
    }

    @JavascriptInterface
    fun abortStt() {
        sttAborted = true
        sttActive = false
        sttFinished = true
        mainHandler.post {
            cleanupSttResourcesMain(cancelRecognizer = true, deleteTempFile = true)
            abandonMediaPause()
            emitJs("onVoicySttLevel", "0")
        }
    }

    // -------------------------------------------------------------------------
    // Android TextToSpeech TTS
    // -------------------------------------------------------------------------

    @JavascriptInterface
    fun isTtsReady(): Boolean = ttsReady

    @JavascriptInterface
    fun listAndroidVoices(): String {
        val tts = textToSpeech ?: return "[]"
        if (!ttsReady) return "[]"
        return try {
            val voices = tts.voices ?: emptySet()
            val sorted = voices.sortedWith(
                compareBy<Voice>(
                    { if (it.locale?.language?.equals("en", ignoreCase = true) == true) 0 else 1 },
                    { it.locale?.toLanguageTag().orEmpty() },
                    { it.name.orEmpty() }
                )
            )
            val arr = JSONArray()
            for (v in sorted) {
                val loc = v.locale?.toLanguageTag().orEmpty()
                val qualityLabel = when (v.quality) {
                    Voice.QUALITY_VERY_HIGH -> "Very High"
                    Voice.QUALITY_HIGH -> "High"
                    Voice.QUALITY_NORMAL -> "Normal"
                    Voice.QUALITY_LOW -> "Low"
                    else -> "Default"
                }
                val netLabel = if (v.isNetworkConnectionRequired) "Network" else "Offline"
                arr.put(JSONObject().apply {
                    put("name", v.name)
                    put("locale", loc)
                    put("description", "$loc · $qualityLabel · $netLabel")
                    put("quality", v.quality)
                    put("network", v.isNetworkConnectionRequired)
                })
            }
            arr.toString()
        } catch (e: Throwable) {
            Log.e(TAG, "listAndroidVoices failed", e)
            "[]"
        }
    }

    @JavascriptInterface
    fun speakQueued(
        requestId: String,
        text: String,
        rawText: String,
        voiceName: String,
        volumePercent: Int,
        rate: Float,
        pitch: Float,
        interrupt: Boolean,
        saveToDataset: Boolean
    ) {
        val reqId = requestId.ifBlank { "tts_${System.currentTimeMillis()}" }
        if (text.isBlank()) {
            emitJs("onVoicyTtsEvent", JSONObject.quote(reqId), JSONObject.quote("done"), JSONObject.quote(""))
            return
        }
        if (interrupt) {
            clearTtsQueue()
        }
        val job = TtsJob(
            requestId = reqId,
            text = text,
            rawText = rawText.ifBlank { text },
            voiceName = voiceName,
            volumePercent = volumePercent.coerceIn(0, 100),
            rate = rate.coerceIn(0.5f, 2.0f),
            pitch = pitch.coerceIn(0.5f, 2.0f),
            saveToDataset = saveToDataset
        )
        ttsQueue.add(job)
        ensureTtsConsumerRunning()
    }

    private fun ensureTtsConsumerRunning() {
        synchronized(ttsConsumerLock) {
            if (ttsConsumerJob?.isActive == true) return
            ttsConsumerJob = scope.launch {
                while (true) {
                    val job = ttsQueue.poll() ?: break
                    if (job.cancelled) {
                        emitJs("onVoicyTtsEvent", JSONObject.quote(job.requestId), JSONObject.quote("cancelled"), JSONObject.quote(""))
                        continue
                    }
                    activeTtsJob = job
                    try {
                        processTtsJob(job)
                    } finally {
                        if (activeTtsJob === job) activeTtsJob = null
                    }
                }
            }
        }
    }

    private fun splitTtsText(text: String): List<String> {
        val maxLen = minOf(TextToSpeech.getMaxSpeechInputLength() - 16, 3500).coerceAtLeast(256)
        if (text.length <= maxLen) return listOf(text)
        val chunks = mutableListOf<String>()
        var start = 0
        while (start < text.length) {
            val end = (start + maxLen).coerceAtMost(text.length)
            if (end >= text.length) {
                chunks.add(text.substring(start).trim())
                break
            }
            var splitAt = -1
            for (i in end downTo start + (maxLen / 2)) {
                val c = text[i - 1]
                if (c == '.' || c == '!' || c == '?' || c == '\n') {
                    splitAt = i
                    break
                }
            }
            if (splitAt < 0) {
                for (i in end downTo start + (maxLen / 2)) {
                    if (text[i - 1].isWhitespace()) {
                        splitAt = i
                        break
                    }
                }
            }
            if (splitAt < 0) splitAt = end
            val piece = text.substring(start, splitAt).trim()
            if (piece.isNotEmpty()) chunks.add(piece)
            start = splitAt
        }
        return chunks.filter { it.isNotEmpty() }
    }

    private suspend fun processTtsJob(job: TtsJob) {
        try {
            val ready = if (ttsReady) true else (withTimeoutOrNull(TTS_INIT_WAIT_MS) { ttsInitDeferred.await() } ?: false)
            val tts = textToSpeech
            if (!ready || tts == null) {
                emitJs("onVoicyTtsEvent", JSONObject.quote(job.requestId), JSONObject.quote("error"), JSONObject.quote("Android TTS not ready"))
                return
            }
            if (job.cancelled) {
                emitJs("onVoicyTtsEvent", JSONObject.quote(job.requestId), JSONObject.quote("cancelled"), JSONObject.quote(""))
                return
            }

            var actualVoiceName: String? = tts.voice?.name
            var actualLocale = tts.voice?.locale?.toLanguageTag() ?: Locale.getDefault().toLanguageTag()
            if (job.voiceName.isNotBlank()) {
                val match = tts.voices?.firstOrNull { it.name == job.voiceName }
                if (match != null) {
                    tts.voice = match
                    actualVoiceName = match.name
                    actualLocale = match.locale?.toLanguageTag() ?: actualLocale
                }
            }
            tts.setSpeechRate(job.rate)
            tts.setPitch(job.pitch)

            val chunks = splitTtsText(job.text)
            val pcmOut = ByteArrayOutputStream()
            var sampleRate = 0

            tmpDir.mkdirs()
            for ((index, chunk) in chunks.withIndex()) {
                if (job.cancelled) {
                    emitJs("onVoicyTtsEvent", JSONObject.quote(job.requestId), JSONObject.quote("cancelled"), JSONObject.quote(""))
                    return
                }
                val uttId = "${job.requestId}_$index"
                val chunkFile = File(tmpDir, "tts_${System.currentTimeMillis()}_$index.wav")
                val waiter = CompletableDeferred<Boolean>()
                ttsUtteranceWaiters[uttId] = waiter

                val enqueueRes = tts.synthesizeToFile(chunk, Bundle(), chunkFile, uttId)
                if (enqueueRes != TextToSpeech.SUCCESS) {
                    ttsUtteranceWaiters.remove(uttId)
                    chunkFile.delete()
                    emitJs("onVoicyTtsEvent", JSONObject.quote(job.requestId), JSONObject.quote("error"), JSONObject.quote("synthesizeToFile failed"))
                    return
                }

                val ok = withTimeoutOrNull(TTS_SYNTH_TIMEOUT_MS) { waiter.await() } ?: false
                ttsUtteranceWaiters.remove(uttId)
                if (job.cancelled) {
                    chunkFile.delete()
                    emitJs("onVoicyTtsEvent", JSONObject.quote(job.requestId), JSONObject.quote("cancelled"), JSONObject.quote(""))
                    return
                }
                if (!ok) {
                    chunkFile.delete()
                    emitJs("onVoicyTtsEvent", JSONObject.quote(job.requestId), JSONObject.quote("error"), JSONObject.quote("TTS synthesis error"))
                    return
                }

                val parsed = parseAndNormalizeWav(chunkFile)
                chunkFile.delete()
                if (parsed == null) {
                    emitJs("onVoicyTtsEvent", JSONObject.quote(job.requestId), JSONObject.quote("error"), JSONObject.quote("Unsupported synthesized WAV format"))
                    return
                }
                if (sampleRate == 0) {
                    sampleRate = parsed.sampleRate
                    pcmOut.write(parsed.pcmLe16Mono)
                } else if (parsed.sampleRate == sampleRate) {
                    pcmOut.write(parsed.pcmLe16Mono)
                } else {
                    Log.w(TAG, "Chunk sample rate mismatch (${parsed.sampleRate} vs $sampleRate); skipping merge")
                }
            }

            val mergedPcm = pcmOut.toByteArray()
            if (mergedPcm.isEmpty() || sampleRate <= 0) {
                emitJs("onVoicyTtsEvent", JSONObject.quote(job.requestId), JSONObject.quote("done"), JSONObject.quote(""))
                return
            }

            if (job.saveToDataset && datasetCollectionEnabled && !job.cancelled) {
                val enginePkg = tts.defaultEngine
                val savedId = synchronized(datasetLock) {
                    saveSampleLocked(
                        source = "tts",
                        pcm = mergedPcm,
                        sampleRate = sampleRate,
                        rawText = job.rawText,
                        finalText = job.text,
                        locale = actualLocale,
                        voice = actualVoiceName,
                        engine = enginePkg,
                        target = null,
                        sessionId = null,
                        preprocessed = true
                    )
                }
                if (savedId != null) {
                    emitJs("onVoicyDatasetChanged")
                }
            }

            if (job.cancelled) {
                emitJs("onVoicyTtsEvent", JSONObject.quote(job.requestId), JSONObject.quote("cancelled"), JSONObject.quote(""))
                return
            }

            emitJs("onVoicyTtsEvent", JSONObject.quote(job.requestId), JSONObject.quote("started"), JSONObject.quote(""))
            requestMediaPause()

            var track: AudioTrack? = null
            try {
                val minBufSize = AudioTrack.getMinBufferSize(
                    sampleRate,
                    AudioFormat.CHANNEL_OUT_MONO,
                    AudioFormat.ENCODING_PCM_16BIT
                ).coerceAtLeast(TTS_WRITE_CHUNK_BYTES)
                track = AudioTrack.Builder()
                    .setAudioAttributes(
                        AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                            .build()
                    )
                    .setAudioFormat(
                        AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(sampleRate)
                            .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                            .build()
                    )
                    .setBufferSizeInBytes(minBufSize)
                    .setTransferMode(AudioTrack.MODE_STREAM)
                    .build()

                val vol = (job.volumePercent / 100f).coerceIn(0f, 1f)
                track.setVolume(vol)
                currentAudioTrack = track
                track.play()

                var offset = 0
                while (offset < mergedPcm.size && !job.cancelled) {
                    val toWrite = minOf(TTS_WRITE_CHUNK_BYTES, mergedPcm.size - offset)
                    val written = track.write(mergedPcm, offset, toWrite)
                    if (written <= 0) break
                    offset += written
                }
            } finally {
                try {
                    track?.stop()
                } catch (_: Throwable) {
                }
                try {
                    track?.release()
                } catch (_: Throwable) {
                }
                if (currentAudioTrack === track) {
                    currentAudioTrack = null
                }
                abandonMediaPause()
            }

            if (job.cancelled) {
                emitJs("onVoicyTtsEvent", JSONObject.quote(job.requestId), JSONObject.quote("cancelled"), JSONObject.quote(""))
            } else {
                emitJs("onVoicyTtsEvent", JSONObject.quote(job.requestId), JSONObject.quote("done"), JSONObject.quote(""))
            }
        } catch (e: Throwable) {
            Log.e(TAG, "processTtsJob failed", e)
            abandonMediaPause()
            emitJs(
                "onVoicyTtsEvent",
                JSONObject.quote(job.requestId),
                JSONObject.quote("error"),
                JSONObject.quote(e.message ?: "TTS playback error")
            )
        }
    }

    private fun stopAudioTrack() {
        val track = currentAudioTrack
        currentAudioTrack = null
        try {
            track?.stop()
        } catch (_: Throwable) {
        }
        try {
            track?.release()
        } catch (_: Throwable) {
        }
    }

    @JavascriptInterface
    fun cancelTts(requestId: String) {
        val active = activeTtsJob
        if (requestId.isBlank() || (active != null && active.requestId == requestId)) {
            active?.cancelled = true
            try {
                textToSpeech?.stop()
            } catch (_: Throwable) {
            }
            stopAudioTrack()
            return
        }
        val iterator = ttsQueue.iterator()
        while (iterator.hasNext()) {
            val job = iterator.next()
            if (job.requestId == requestId) {
                job.cancelled = true
                iterator.remove()
                emitJs("onVoicyTtsEvent", JSONObject.quote(requestId), JSONObject.quote("cancelled"), JSONObject.quote(""))
            }
        }
    }

    @JavascriptInterface
    fun clearTtsQueue() {
        activeTtsJob?.cancelled = true
        while (true) {
            val job = ttsQueue.poll() ?: break
            job.cancelled = true
            emitJs("onVoicyTtsEvent", JSONObject.quote(job.requestId), JSONObject.quote("cancelled"), JSONObject.quote(""))
        }
        try {
            textToSpeech?.stop()
        } catch (_: Throwable) {
        }
        stopAudioTrack()
        abandonMediaPause()
    }

    @JavascriptInterface
    fun destroy() {
        sttAborted = true
        sttActive = false
        sttFinished = true
        clearTtsQueue()
        scope.cancel()
        mainHandler.post {
            cleanupSttResourcesMain(cancelRecognizer = true, deleteTempFile = true)
            try {
                speechRecognizer?.destroy()
            } catch (_: Throwable) {
            }
            speechRecognizer = null
            try {
                textToSpeech?.shutdown()
            } catch (_: Throwable) {
            }
            textToSpeech = null
        }
        abandonMediaPause()
    }
}
