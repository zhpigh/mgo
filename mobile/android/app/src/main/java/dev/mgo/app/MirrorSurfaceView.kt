// SPDX-License-Identifier: Apache-2.0
//
// Hardware-accelerated H.264 mirror surface using Android SurfaceView + MediaCodec
// directly targeting the Surface (zero CPU software decode), with lightweight Bitmap
// fallback for PNG frames and 0ms touch-to-pointer human preemption.

package dev.mgo.app

import android.content.Context
import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.Rect
import android.media.MediaCodec
import android.media.MediaFormat
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import kotlin.math.max
import kotlin.math.min

class MirrorSurfaceView(context: Context) : SurfaceView(context), SurfaceHolder.Callback {

    var targetWidth: Int = 360
    var targetHeight: Int = 640
    var onPointerEvent: ((type: String, x: Int, y: Int) -> Unit)? = null

    private val codecLock = Any()
    private var codec: MediaCodec? = null
    private var surfaceReady: Surface? = null
    private var cachedConfig: ByteArray? = null
    private var configQueuedForCurrentCodec: Boolean = false

    init {
        holder.addCallback(this)
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        synchronized(codecLock) {
            surfaceReady = holder.surface
            val cfg = cachedConfig
            if (cfg != null) {
                ensureDecoderConfigured(targetWidth, targetHeight)
                if (!configQueuedForCurrentCodec) {
                    queueToDecoderLocked(cfg, 0L, MediaCodec.BUFFER_FLAG_CODEC_CONFIG)
                    configQueuedForCurrentCodec = true
                }
            }
        }
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        synchronized(codecLock) {
            surfaceReady = holder.surface
        }
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        synchronized(codecLock) {
            surfaceReady = null
            // Keep cachedConfig intact so SPS/PPS replays cleanly on the next surfaceCreated.
            releaseDecoderLocked()
        }
    }

    /**
     * Feeds a raw mgo WebSocket binary mirror packet:
     * `[kind: u8][seq: u32 BE][timestamp_ms: u64 BE][payload...]`
     * kind: 1 = h264_config (SPS/PPS Annex-B), 2 = h264_keyframe, 3 = h264_delta, 4 = png
     */
    fun feedWireFrame(packet: ByteArray) {
        if (packet.size <= 13) return
        val kind = packet[0].toInt() and 0xFF
        var tsMs = 0L
        for (i in 5 until 13) {
            tsMs = (tsMs shl 8) or (packet[i].toLong() and 0xFFL)
        }
        val payload = packet.copyOfRange(13, packet.size)

        when (kind) {
            1 -> {
                synchronized(codecLock) {
                    cachedConfig = payload.copyOf()
                    ensureDecoderConfigured(targetWidth, targetHeight)
                    if (codec != null) {
                        queueToDecoderLocked(payload, tsMs * 1000L, MediaCodec.BUFFER_FLAG_CODEC_CONFIG)
                        configQueuedForCurrentCodec = true
                    }
                }
            }
            2 -> {
                synchronized(codecLock) {
                    ensureDecoderConfigured(targetWidth, targetHeight)
                    val cfg = cachedConfig
                    if (codec != null && cfg != null && !configQueuedForCurrentCodec) {
                        queueToDecoderLocked(cfg, tsMs * 1000L, MediaCodec.BUFFER_FLAG_CODEC_CONFIG)
                        configQueuedForCurrentCodec = true
                    }
                    queueToDecoderLocked(payload, tsMs * 1000L, MediaCodec.BUFFER_FLAG_KEY_FRAME)
                    drainDecoderLocked()
                }
            }
            3 -> {
                synchronized(codecLock) {
                    if (codec != null) {
                        queueToDecoderLocked(payload, tsMs * 1000L, 0)
                        drainDecoderLocked()
                    }
                }
            }
            4 -> renderPngFallback(payload)
        }
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        val type = when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> "pointer_down"
            MotionEvent.ACTION_MOVE -> "pointer_move"
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> "pointer_up"
            else -> return super.onTouchEvent(event)
        }
        val mapped = mapTouchToTarget(event.x, event.y) ?: return true
        onPointerEvent?.invoke(type, mapped.first, mapped.second)
        return true
    }

    private fun mapTouchToTarget(vx: Float, vy: Float): Pair<Int, Int>? {
        val vw = width.toFloat()
        val vh = height.toFloat()
        if (vw <= 0f || vh <= 0f || targetWidth <= 0 || targetHeight <= 0) return null

        val targetAspect = targetWidth.toFloat() / targetHeight.toFloat()
        val viewAspect = vw / vh
        val left: Float
        val top: Float
        val drawW: Float
        val drawH: Float
        if (viewAspect > targetAspect) {
            drawH = vh
            drawW = drawH * targetAspect
            left = (vw - drawW) * 0.5f
            top = 0f
        } else {
            drawW = vw
            drawH = drawW / targetAspect
            left = 0f
            top = (vh - drawH) * 0.5f
        }
        val nx = min(max((vx - left) / drawW, 0f), 1f)
        val ny = min(max((vy - top) / drawH, 0f), 1f)
        return Pair((nx * targetWidth).toInt(), (ny * targetHeight).toInt())
    }

    private fun ensureDecoderConfigured(w: Int, h: Int) {
        if (codec != null) return
        val surface = surfaceReady ?: return
        runCatching {
            val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, max(16, w), max(16, h))
            val dec = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
            dec.configure(format, surface, null, 0)
            dec.start()
            codec = dec
        }
    }

    private fun queueToDecoderLocked(payload: ByteArray, ptsUs: Long, flags: Int) {
        val dec = codec ?: return
        runCatching {
            val idx = dec.dequeueInputBuffer(5_000L)
            if (idx >= 0) {
                val buf = dec.getInputBuffer(idx) ?: return
                buf.clear()
                buf.put(payload)
                dec.queueInputBuffer(idx, 0, payload.size, ptsUs, flags)
            }
        }
    }

    private fun drainDecoderLocked() {
        val dec = codec ?: return
        val info = MediaCodec.BufferInfo()
        runCatching {
            while (true) {
                val outIdx = dec.dequeueOutputBuffer(info, 0L)
                if (outIdx >= 0) {
                    dec.releaseOutputBuffer(outIdx, true)
                } else {
                    break
                }
            }
        }
    }

    private fun renderPngFallback(pngBytes: ByteArray) {
        val bmp = BitmapFactory.decodeByteArray(pngBytes, 0, pngBytes.size) ?: return
        val canvas = runCatching { holder.lockCanvas() }.getOrNull()
        if (canvas != null) {
            try {
                canvas.drawColor(Color.BLACK)
                val dst = computeAspectFitRect(canvas.width, canvas.height, bmp.width, bmp.height)
                canvas.drawBitmap(bmp, null, dst, null)
            } finally {
                holder.unlockCanvasAndPost(canvas)
            }
        }
        bmp.recycle()
    }

    private fun computeAspectFitRect(cw: Int, ch: Int, bw: Int, bh: Int): Rect {
        val targetAspect = bw.toFloat() / max(1, bh).toFloat()
        val viewAspect = cw.toFloat() / max(1, ch).toFloat()
        return if (viewAspect > targetAspect) {
            val w = (ch * targetAspect).toInt()
            val x = (cw - w) / 2
            Rect(x, 0, x + w, ch)
        } else {
            val h = (cw / targetAspect).toInt()
            val y = (ch - h) / 2
            Rect(0, y, cw, y + h)
        }
    }

    fun releaseDecoder(clearCachedConfig: Boolean = false) {
        synchronized(codecLock) {
            releaseDecoderLocked()
            if (clearCachedConfig) {
                cachedConfig = null
            }
        }
    }

    private fun releaseDecoderLocked() {
        runCatching {
            codec?.stop()
            codec?.release()
        }
        codec = null
        configQueuedForCurrentCodec = false
    }
}
