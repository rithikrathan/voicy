import React, { useEffect, useRef } from 'react';
import { OrbState } from '../types/voicy';

export interface VectorOrbProps {
  state: OrbState;
  audioLevelRef?: React.MutableRefObject<number>;
  audioLevel?: number;
  dragOffsetYRef?: React.MutableRefObject<number>;
  isDraggingRef?: React.MutableRefObject<boolean>;
  scaleMode?: 'button' | 'full';
  className?: string;
}

const N = 420;
const TRAIL_LEN = 4;
const REF_RADIUS = 115.0;
const ORB_COLOR = '#ef4444';
const TWO_PI = Math.PI * 2;

export const VectorOrb: React.FC<VectorOrbProps> = ({
  state,
  audioLevelRef,
  audioLevel = 0,
  dragOffsetYRef,
  isDraggingRef,
  scaleMode = 'button',
  className = '',
}) => {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const pointsRef = useRef<[number, number, number][]>([]);
  const fallbackAudioRef = useRef(audioLevel);
  const startTimeRef = useRef<number>(performance.now());

  useEffect(() => {
    fallbackAudioRef.current = audioLevel;
  }, [audioLevel]);

  useEffect(() => {
    fetch('/points.json')
      .then((res) => res.json())
      .then((data) => {
        if (Array.isArray(data) && data.length === N) {
          pointsRef.current = data;
        }
      })
      .catch(() => {});
  }, []);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext('2d', { alpha: true });
    if (!ctx) return;

    let animId = 0;

    // Zero-allocation per-frame buffers. Allocated exactly once per mount.
    const ox = new Float32Array(N);
    const oy = new Float32Array(N);
    const velX = new Float32Array(N);
    const velY = new Float32Array(N);
    const histX = new Float32Array(N * TRAIL_LEN);
    const histY = new Float32Array(N * TRAIL_LEN);
    const inertia = new Float32Array(N);
    const flockPhase = new Float32Array(N);

    // Projected frame data (avoids allocating 420 objects every frame).
    const projX = new Float32Array(N);
    const projY = new Float32Array(N);
    const projR = new Float32Array(N);
    const projA = new Float32Array(N);
    const projVz = new Float32Array(N);
    const projDispSq = new Float32Array(N);

    let histInit = false;
    let prevDragY = dragOffsetYRef?.current ?? 0;

    // Deterministic per-dot boid personality traits (computed once).
    for (let i = 0; i < N; i++) {
      const seed = Math.sin(i * 12.9898) * 43758.5453;
      inertia[i] = 0.55 + 0.8 * (seed - Math.floor(seed));
      flockPhase[i] = ((i % 13) - 6) * 0.14;
    }

    const resize = () => {
      const dpr = window.devicePixelRatio || 1;
      const rect = canvas.getBoundingClientRect();
      const cssW = rect.width || canvas.clientWidth || 1;
      const cssH = rect.height || canvas.clientHeight || 1;
      const w = Math.max(1, Math.round(cssW * dpr));
      const h = Math.max(1, Math.round(cssH * dpr));
      if (canvas.width !== w || canvas.height !== h) {
        canvas.width = w;
        canvas.height = h;
      }
      // Never let stale trail history draw corner-to-center streaks.
      histInit = false;
    };
    resize();

    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined') {
      observer = new ResizeObserver(resize);
      observer.observe(canvas);
    }
    window.addEventListener('resize', resize);

    const render = () => {
      if (document.hidden) {
        animId = requestAnimationFrame(render);
        return;
      }

      const dpr = window.devicePixelRatio || 1;
      const width = canvas.width / dpr;
      const height = canvas.height / dpr;
      // Guard zero-size frames so typed arrays never receive NaN.
      if (width < 4 || height < 4) {
        animId = requestAnimationFrame(render);
        return;
      }

      const now = performance.now();
      const time = (now - startTimeRef.current) / 1000.0;

      ctx.save();
      ctx.scale(dpr, dpr);
      ctx.clearRect(0, 0, width, height);

      const centerX = width / 2;
      const centerY = height / 2;
      const R = Math.min(width, height) * (scaleMode === 'full' ? 0.44 : 0.46);

      // Proportional shrinking keeps the orb crisp inside the record button.
      const orbScale = Math.max(0.42, Math.min(1.0, R / REF_RADIUS));
      const baseDotR = 2.1 * orbScale;
      const strokeW = Math.max(0.32, 0.7 * orbScale);

      // Closed harmonic rotations (seamless at 60fps)
      let yaw = time * 0.8;
      let pitchDeg = 20.0;
      let rollDeg = 0.0;

      // State dynamic parameters:
      // idle: Sleeping
      // listening: Listening (voice ripples)
      // transcribing: Working (gyro precession & ring sweep)
      // response: Retrying (kinetic surge)
      // compute: Streaming (rotating dual counter-helical streams)
      let ringRelief = 0.0;
      let ringAlpha = 0.0;
      let ringY = 10.0;
      let voiceWave = 0.0;
      let retPulse = 0.0;
      let sleepBreath = 1.0;
      let sleepScale = 1.0;
      let streamT = time * 3.5;

      if (state === 'idle') {
        yaw = time * 0.25;
        sleepBreath = Math.sin(time * 1.5) * 0.5 + 0.5;
        sleepScale = 1.0 + (0.95 + 0.04 * sleepBreath - 1.0);
      } else if (state === 'listening') {
        yaw = time * 0.9;
        // acoustic voice ripples handled per point
      } else if (state === 'transcribing') {
        yaw = time * 1.35;
        const wPhase = (time % 2.0) / 2.0;
        ringY = 1.35 - 2.7 * wPhase;
        ringAlpha = Math.sin(wPhase * Math.PI);
        const gyro = time * 2.2;
        pitchDeg = 20.0 + 8.0 * Math.cos(gyro);
        rollDeg = 11.0 * Math.sin(gyro);
      } else if (state === 'response') {
        // Retrying state: kinetic surge pulsation
        const retPhase = (time % 2.4) / 2.4;
        retPulse = Math.pow(Math.sin(retPhase * Math.PI), 2.5);
        yaw = time * 1.5 + Math.sin(time * 2.618) * 0.45;
      } else if (state === 'compute') {
        // Streaming state: rotating dual counter-helical quantum streams
        yaw = time * 0.6;
        streamT = time * 4.2;
      }

      const pitch = (pitchDeg * Math.PI) / 180.0;
      const roll = (rollDeg * Math.PI) / 180.0;
      const cp = Math.cos(pitch);
      const sp = Math.sin(pitch);
      const cr = Math.cos(roll);
      const sr = Math.sin(roll);
      const cosYaw = Math.cos(yaw);
      const sinYaw = Math.sin(yaw);

      const pList = pointsRef.current;
      const hasPts = pList.length === N;

      // Ref-driven live audio level: no React re-render per frame.
      const rawLvlRaw = audioLevelRef ? audioLevelRef.current : fallbackAudioRef.current;
      const rawLvl = rawLvlRaw || 0.0;

      // Swipe physics input.
      const curDragY = dragOffsetYRef?.current ?? 0;
      const dragging = isDraggingRef?.current ?? false;
      let dragDelta = curDragY - prevDragY;
      prevDragY = curDragY;
      dragDelta = Math.max(-24, Math.min(24, dragDelta));
      const dragSpeed = Math.abs(dragDelta);
      const swipeActive = dragSpeed > 0.05;

      const kSpring = dragging ? 0.095 : 0.19;
      const damping = dragging ? 0.78 : 0.74;
      const maxOffset = R * 0.55;
      const firstFrame = !histInit;
      let energySum = 0.0;

      // Sustained boid wake while a slow/paused swipe keeps the orb displaced.
      const holdWake =
        dragging && Math.abs(curDragY) > 6
          ? Math.sign(curDragY) * Math.min(1.0, Math.abs(curDragY) / 70.0) * 0.55
          : 0.0;

      ctx.strokeStyle = ORB_COLOR;
      ctx.lineCap = 'round';

      for (let i = 0; i < N; i++) {
        const y0 = hasPts ? pList[i][1] : 1.0 - (2.0 * (i + 0.5)) / N;
        const r0 = hasPts ? 0.0 : Math.sqrt(Math.max(0.001, 1.0 - y0 * y0));
        const th0 = hasPts ? 0.0 : i * 2.39996323;
        const px0 = hasPts ? pList[i][0] : r0 * Math.cos(th0);
        const pz0 = hasPts ? pList[i][2] : r0 * Math.sin(th0);

        const px1 = px0 * cosYaw + pz0 * sinYaw;
        const pz1 = -px0 * sinYaw + pz0 * cosYaw;

        const vy1 = y0 * cp - pz1 * sp;
        const vz1 = y0 * sp + pz1 * cp;

        const vx = rollDeg !== 0.0 ? px1 * cr - vy1 * sr : px1;
        const vy = rollDeg !== 0.0 ? px1 * sr + vy1 * cr : vy1;
        const vz = vz1;

        const d = (vz + 1.0) * 0.5;
        const frontMask = vz >= 0.0 ? 1.0 : Math.max(0.0, Math.min(1.0, (vz + 0.15) / 0.15));

        let glow = 0.0;
        ringRelief = 0.0;
        voiceWave = 0.0;

        if (state === 'idle') {
          glow = (Math.sin(i * 1.7 + time * 0.8) * 0.5 + 0.5) * 0.35 * sleepBreath;
        } else if (state === 'listening') {
          // Dynamic harmonic undulation with amplified sine ripples.
          const gatedLvl = rawLvl > 0.03 ? Math.min(1.0, (rawLvl - 0.03) * 2.2) : 0.0;

          const voicePulse = Math.sin(time * 5.8) * 0.5 + 0.5;
          if (Math.abs(y0) < 0.45) {
            glow = (1.0 - Math.abs(y0) / 0.45) * (0.35 + 0.45 * voicePulse + 0.35 * gatedLvl) * frontMask;
          }
          if (Math.abs(y0) < 0.55) {
            const waveAmp = 0.05 + gatedLvl * 0.085;
            voiceWave = Math.sin(vx * 4.5 + time * 7.5) * waveAmp * (1.0 - Math.abs(y0) / 0.55);
          }
        } else if (state === 'transcribing') {
          const ringDist = Math.abs(vy * 0.866 + vz * 0.5 - ringY);
          if (ringDist < 0.28) {
            glow = (1.0 - ringDist / 0.28) * ringAlpha * (0.35 + 0.65 * frontMask);
            ringRelief = (1.0 - ringDist / 0.28) * 0.08 * ringAlpha;
          }
        } else if (state === 'response') {
          // Retrying: kinetic surge pulse
          glow = (0.15 + 0.85 * (Math.sin(d * Math.PI * 2 - time * 7.0) * 0.5 + 0.5)) * retPulse;
        } else if (state === 'compute') {
          // Streaming: dual counter-helical streams
          const streamH1 = Math.sin(y0 * 5.5 - streamT + px0 * 3.5 + pz0 * 3.5);
          const streamH2 = Math.sin(y0 * 5.5 - streamT - px0 * 3.5 - pz0 * 3.5);
          const v1 = streamH1 > 0.45 ? (streamH1 - 0.45) / 0.55 : 0.0;
          const v2 = streamH2 > 0.45 ? (streamH2 - 0.45) / 0.55 : 0.0;
          glow = Math.pow(Math.max(v1, v2), 1.6) * frontMask;
        }

        const baseVx = vx * (1.0 + ringRelief) * sleepScale;
        const baseVy = (vy + voiceWave) * (1.0 + ringRelief) * sleepScale;

        const targetX = centerX + baseVx * R;
        const targetY = centerY - baseVy * R;

        // Swipe wake impulse: dots lag opposite to the translated button.
        if (swipeActive || holdWake !== 0.0) {
          const wake = dragDelta * 0.55 + holdWake;
          velY[i] -= wake * inertia[i];
          velX[i] +=
            wake * flockPhase[i] * (0.65 + 0.35 * (1.0 - d)) * Math.sin(time * 6.0 + i * 0.7);
        }

        // Elastic spring back toward the canonical sphere position.
        velX[i] = (velX[i] - ox[i] * kSpring) * damping;
        velY[i] = (velY[i] - oy[i] * kSpring) * damping;
        ox[i] += velX[i];
        oy[i] += velY[i];

        if (ox[i] > maxOffset) {
          ox[i] = maxOffset;
        } else if (ox[i] < -maxOffset) {
          ox[i] = -maxOffset;
        }
        if (oy[i] > maxOffset) {
          oy[i] = maxOffset;
        } else if (oy[i] < -maxOffset) {
          oy[i] = -maxOffset;
        }

        // Snap residual jitter so the resting orb is rock-steady.
        if (!dragging && Math.abs(curDragY) < 0.5) {
          if (Math.abs(ox[i]) < 0.02) {
            ox[i] = 0;
            velX[i] = 0;
          }
          if (Math.abs(oy[i]) < 0.02) {
            oy[i] = 0;
            velY[i] = 0;
          }
        }

        const drawX = targetX + ox[i];
        const drawY = targetY + oy[i];

        const dispSq = ox[i] * ox[i] + oy[i] * oy[i];
        energySum += Math.sqrt(dispSq);

        const restDotR = (0.55 + 0.85 * d) * baseDotR;
        const dotR = restDotR * (1.0 + 0.75 * glow);

        const restA = Math.max(0.20, Math.min(0.50, 0.20 + 0.30 * d));
        const normalA = Math.max(restA, Math.min(1.0, restA + 0.85 * glow));
        const sleepA = Math.max(0.10, Math.min(0.68, 0.14 + 0.22 * d + glow));
        const a = state === 'idle' ? sleepA : normalA;

        projX[i] = drawX;
        projY[i] = drawY;
        projR[i] = dotR;
        projA[i] = a;
        projVz[i] = vz;
        projDispSq[i] = dispSq;

        const base = i * TRAIL_LEN;
        if (firstFrame) {
          for (let k = 0; k < TRAIL_LEN; k++) {
            histX[base + k] = drawX;
            histY[base + k] = drawY;
          }
        } else {
          for (let k = TRAIL_LEN - 1; k >= 1; k--) {
            histX[base + k] = histX[base + k - 1];
            histY[base + k] = histY[base + k - 1];
          }
          histX[base] = drawX;
          histY[base] = drawY;
        }
      }

      histInit = true;

      const motionEnergy = Math.min(1.0, energySum / N / (R * 0.16));
      const latticeScale = Math.max(0.25, 1.0 - motionEnergy * 0.75);

      // All comet trails batched into TRAIL_LEN - 1 = 3 stroke calls.
      if (motionEnergy > 0.01) {
        ctx.strokeStyle = ORB_COLOR;
        ctx.lineCap = 'round';
        for (let k = TRAIL_LEN - 1; k >= 1; k--) {
          const age = TRAIL_LEN - k;
          ctx.globalAlpha = Math.min(0.45, 0.14 + motionEnergy * 0.35) * (age / TRAIL_LEN);
          ctx.lineWidth = Math.max(0.32, baseDotR * (0.45 + 0.2 * age));
          ctx.beginPath();
          for (let i = 0; i < N; i++) {
            if (projDispSq[i] <= 0.45) continue;
            const base = i * TRAIL_LEN;
            ctx.moveTo(histX[base + k], histY[base + k]);
            ctx.lineTo(histX[base + k - 1], histY[base + k - 1]);
          }
          ctx.stroke();
        }
      }

      // Constellation lattice lines stretch with the displaced points, batched
      // into 3 depth buckets.
      const bucketAlphas = [0.05, 0.11, 0.17];
      ctx.strokeStyle = ORB_COLOR;
      ctx.lineWidth = strokeW;
      for (let b = 0; b < 3; b++) {
        ctx.globalAlpha = bucketAlphas[b] * latticeScale;
        ctx.beginPath();
        for (let i = 0; i < N - 21; i++) {
          const j = i + 21;
          if (projVz[i] <= -0.12 || projVz[j] <= -0.12) continue;
          const avgZ = (projVz[i] + projVz[j]) * 0.5;
          const bucket = avgZ < 0.15 ? 0 : avgZ < 0.55 ? 1 : 2;
          if (bucket !== b) continue;
          ctx.moveTo(projX[i], projY[i]);
          ctx.lineTo(projX[j], projY[j]);
        }
        ctx.stroke();
      }

      // Render leading dots crisp in the exact #ef4444 theme.
      ctx.fillStyle = ORB_COLOR;
      for (let i = 0; i < N; i++) {
        ctx.globalAlpha = projA[i];
        ctx.beginPath();
        ctx.arc(projX[i], projY[i], projR[i], 0, TWO_PI);
        ctx.fill();
      }

      ctx.restore();
      animId = requestAnimationFrame(render);
    };

    render();

    return () => {
      cancelAnimationFrame(animId);
      if (observer) observer.disconnect();
      window.removeEventListener('resize', resize);
    };
  }, [state, scaleMode]);

  return <canvas ref={canvasRef} className={`w-full h-full block ${className}`} />;
};
