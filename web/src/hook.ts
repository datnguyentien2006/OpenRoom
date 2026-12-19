// The E2E driver hook: a read-only window into what this page actually did â€”
// the same numbers the Phase-1 gates judge encoder/decoder health by. Nothing
// here changes behaviour; it exists so a test can report facts, not hopes.
//
// The shape is a contract with web/e2e/helpers.ts and is kept byte-compatible.

import * as media from "./media";
import {
  annotationCanvasRect,
  annotationClearViewers,
  annotationDrawRectStroke,
  annotationLaserSweep,
  annotationObjects,
  annotationSetAllow,
  annotationToggleLayerVisible,
  fileCancel,
  fileChunkCount,
  fileDownload,
  fileListOffers,
  fileObservedChunks,
  fileOfferFromHook,
  fileSha256Hex,
  getAnnotationState,
  getRoster,
  getShareState,
  getWhiteboardState,
  onLocalSpeaking,
  whiteboardAddPage,
  whiteboardAddText,
  whiteboardClearMine,
  whiteboardClearPage,
  whiteboardClose,
  whiteboardDrawArrow,
  whiteboardDrawRect,
  whiteboardDrawStroke,
  whiteboardEraseAt,
  whiteboardExportPng,
  whiteboardLaserCount,
  whiteboardLiveStrokeCount,
  whiteboardMoveLaser,
  whiteboardObjects,
  whiteboardOpen,
  whiteboardPages,
  whiteboardRedo,
  whiteboardSelectPage,
  whiteboardSetAllowDraw,
  whiteboardSetTool,
  whiteboardUndo,
  breakoutHelpQueue,
  breakoutLastEvent,
  getBreakoutState,
} from "./screens/room";
import { addTile, removeTile, setTileFlags, setTileLabel } from "./components/tile";

export type RosterEntryView = {
  participant_id: string;
  name: string;
  role: string;
  mic_muted: boolean;
  camera_off: boolean;
  host_muted: boolean;
  /** Additive: raised hand, absent on a frame from a server that predates it. */
  hand_raised?: boolean;
  /** Additive: speech activity, as the subject's own client reported it. */
  speaking?: boolean;
};

declare global {
  interface Window {
    __or: {
      tiles: () => Array<{ id: string; ready: number; w: number; h: number }>;
      roster: () => RosterEntryView[];
      speaking: (on: boolean) => void;
      /** The screen-share state the room view is painting (server-driven). */
      share: () => { presenterId: string | null; sharePolicy: "all" | "host_only"; sharing: boolean };
      capture: () => { error: string | null; video: boolean; audio: boolean };
      /**
       * The publisher's data channels by contract label, plus the number of
       * channels the subscriber negotiated. `absent` means the channel does
       * not exist; the subscriber count is 0 by design (it offers no data
       * section).
       */
      channels: () => ReturnType<typeof media.dataChannelStates>;
      /** How many data channels the subscriber connection negotiated (0). */
      subChannelCount: () => number;
      /**
       * The reaction broadcasts this page accepted (validated on the way in),
       * newest last: the E2E proof that a gesture crossed the wire.
       */
      reactions: () => ReturnType<typeof media.receivedReactions>;
      /** The applied screen-share sender parameters (null when not sharing). */
      screenSend: () => ReturnType<typeof media.screenSendInfo>;
      /** The adaptive screen tier and the scale it is currently applied at. */
      screenTier: () => ReturnType<typeof media.screenTierInfo>;
      /**
       * Diagnostic: feed one synthetic tier sample to the live tier policy and
       * return the resulting tier. Nothing here changes behaviour unless a
       * sample is supplied.
       */
      screenTierSample: (sample: Parameters<typeof media.injectScreenSample>[0]) => ReturnType<
        typeof media.injectScreenSample
      >;
      /** Diagnostic: stop the adaptive tier poll so injected samples are not raced. */
      screenTierPause: () => void;
      /** Diagnostic: restart the adaptive tier poll for the live share. */
      screenTierResume: () => void;
      /**
       * The whiteboard (Wave4-T2): board state, committed objects on the
       * active page, laser/live-stroke counts, PNG export, page navigation
       * and synthetic draw helpers that drive the same commit paths as the
       * pointer. The channels()/subChannelCount() entries above are unchanged.
       */
      wb: {
        open: () => void;
        close: () => void;
        state: () => ReturnType<typeof getWhiteboardState>;
        objects: () => ReturnType<typeof whiteboardObjects>;
        laserCount: () => number;
        liveStrokeCount: () => number;
        exportPng: () => Promise<{ length: number; base64: string }>;
        pages: () => ReturnType<typeof whiteboardPages>;
        setTool: (name: string) => void;
        setAllowDraw: (allow: boolean) => void;
        drawStroke: (points: Array<{ x: number; y: number }>) => void;
        drawRect: (a: { x: number; y: number }, b: { x: number; y: number }) => void;
        drawArrow: (a: { x: number; y: number }, b: { x: number; y: number }) => void;
        addText: (text: string, at: { x: number; y: number }) => void;
        moveLaser: (at: { x: number; y: number }) => void;
        eraseAt: (at: { x: number; y: number }) => void;
        addPage: () => void;
        selectPage: (page: number) => void;
        undo: () => void;
        redo: () => void;
        clearMine: () => void;
        clearPage: () => void;
      };
      /**
       * Screen annotation (Phase 3B): the layer's state over the shared
       * screen, its committed objects, the presenter's allow/clear verbs and
       * synthetic draw/laser helpers that drive the same commit paths as the
       * pointer. `canvasRect` is the picture rect in CSS px, or null when no
       * layer is mounted.
       */
      ann: {
        state: () => ReturnType<typeof getAnnotationState>;
        objects: () => ReturnType<typeof annotationObjects>;
        setAllow: (v: boolean) => void;
        clearViewers: () => void;
        drawRectStroke: () => void;
        laserSweep: () => void;
        toggleLayerVisible: (visible: boolean) => void;
        canvasRect: () => { x: number; y: number; w: number; h: number } | null;
      };
      /**
       * File transfer (Phase 4C): offer in-memory bytes, list the room's
       * offers with their transfer status, start a download (the promise
       * resolves with the verified SHA-256, "" on cancel/failure), cancel a
       * transfer, hash bytes, count chunks, and count the chunks this page
       * received (the unicast proof).
       */
      files: {
        offerFile: (name: string, bytes: ArrayLike<number> | Array<string>) => string;
        listOffers: () => ReturnType<typeof fileListOffers>;
        download: (fileId: string) => Promise<string>;
        cancel: (transferId: string) => void;
        sha256Hex: (bytes: ArrayLike<number>) => string;
        chunkCount: (fileId: string) => number;
        observedChunks: () => number;
      };
      /**
       * Breakout rooms: the live state this seat renders, the last decoded
       * breakout event (a move, a notice, an announcement) and the host's
       * pending help alerts.
       */
      breakout: {
        state: () => ReturnType<typeof getBreakoutState>;
        lastEvent: () => string;
        helpQueue: () => ReturnType<typeof breakoutHelpQueue>;
      };
      audioStats: () => Promise<{
        outbound: Array<{ packetsSent: number; bytesSent: number; audioLevel: number | null }>;
        inbound: Array<{
          packetsReceived: number;
          bytesReceived: number;
          totalAudioEnergy: number;
          totalSamplesReceived: number;
          concealedSamples: number;
          silentConcealedSamples: number;
          concealmentEvents: number;
          packetsLost: number;
          insertedSamplesForDeceleration: number;
          removedSamplesForAcceleration: number;
          audioLevel: number | null;
          ssrc: number | null;
          jitterBufferDelay: number;
          jitterBufferEmittedCount: number;
        }>;
        elements: Array<{
          id: string;
          tag: string;
          muted: boolean;
          paused: boolean;
          volume: number;
          readyState: number;
          kinds: string[];
          live: number;
        }>;
        receivers: Array<{
          kind: string;
          mid: string | null;
          enabled: boolean;
          muted: boolean;
          readyState: string;
        }>;
      } | null>;
      pubStats: () => Promise<
        Array<{ rid: string | null; frames: number; keyFrames: number; bytes: number }> | null
      >;
      /**
       * The publisher's *encoder-side* diagnostics: why the encoder is capped.
       * `pubStats` carries only cumulative counters; this carries the live
       * `framesPerSecond`, `targetBitrate` and `qualityLimitationReason` for each
       * outbound video (and Chrome's view of the SFU's feedback). Diagnostic
       * only — nothing here changes behaviour.
       */
      pubVideo: () => Promise<{
        out: Array<{
          rid: string | null;
          ssrc: number | null;
          frames: number;
          framesSent: number;
          bytesSent: number;
          fps: number | null;
          targetBitrate: number | null;
          qualityLimitationReason: string | null;
          qualityLimitationDurations: {
            bandwidth: number | null;
            cpu: number | null;
            other: number | null;
            none: number | null;
          };
          nackCount: number;
          pliCount: number;
          retransmittedPacketsSent: number;
        }>;
        /** The nominated candidate pair: Chrome's own send-side estimate. */
        bwe: {
          availableOutgoingBitrate: number | null;
          currentRoundTripTime: number | null;
          totalRoundTripTime: number | null;
          bytesSent: number | null;
        } | null;
        remoteInbound: Array<{
          ssrc: number | null;
          packetsLost: number;
          jitter: number | null;
          roundTripTime: number | null;
          reportsReceived: number | null;
          fractionLost: number | null;
        }>;
      } | null>;
      subStats: () => Promise<{
        video: Array<{
          frames: number;
          dropped: number;
          keyFrames: number;
          lost: number;
          packets: number;
          fps: number | null;
          w: number | null;
          h: number | null;
          ssrc: number | null;
        }>;
        rtt: number | null;
      } | null>;
      /**
       * The tile render primitives, exposed so the render-cost audit can build a
       * synthetic N-tile gallery through the same code the meeting renders with.
       * Test-only: nothing here changes behaviour.
       */
      tile: {
        addTile: typeof addTile;
        setTileFlags: typeof setTileFlags;
        setTileLabel: typeof setTileLabel;
        removeTile: typeof removeTile;
      };
    };
  }
}

export function installHook(): void {
  window.__or = {
    tiles: () =>
      [...document.querySelectorAll<HTMLVideoElement>("#tiles video")].map((video) => ({
        // The wrapper's id tells local from remote ("tile-local" /
        // "tile-remote-..."): a drill that watched the wrong tile would happily
        // measure the camera.
        id: video.closest("div")?.id ?? "",
        ready: video.readyState,
        w: video.videoWidth,
        h: video.videoHeight,
      })),

    roster: () => getRoster(),

    speaking: (on) => onLocalSpeaking(on),

    share: () => getShareState(),

    capture: () => ({
      error: media.getCaptureError(),
      video: (media.getLocalStream()?.getVideoTracks().length ?? 0) > 0,
      audio: (media.getLocalStream()?.getAudioTracks().length ?? 0) > 0,
    }),

    channels: () => media.dataChannelStates(),

    subChannelCount: () => media.subChannelCount(),

    reactions: () => media.receivedReactions(),

    screenSend: () => media.screenSendInfo(),

    screenTier: () => media.screenTierInfo(),

    screenTierSample: (sample) => media.injectScreenSample(sample),

    screenTierPause: () => media.pauseScreenTierLoop(),

    screenTierResume: () => media.resumeScreenTierLoop(),

    wb: {
      open: () => whiteboardOpen(),
      close: () => whiteboardClose(),
      state: () => getWhiteboardState(),
      objects: () => whiteboardObjects(),
      laserCount: () => whiteboardLaserCount(),
      liveStrokeCount: () => whiteboardLiveStrokeCount(),
      exportPng: () => whiteboardExportPng(),
      pages: () => whiteboardPages(),
      setTool: (name) => whiteboardSetTool(name),
      setAllowDraw: (allow) => whiteboardSetAllowDraw(allow),
      drawStroke: (points) => whiteboardDrawStroke(points),
      drawRect: (a, b) => whiteboardDrawRect(a, b),
      drawArrow: (a, b) => whiteboardDrawArrow(a, b),
      addText: (text, at) => whiteboardAddText(text, at),
      moveLaser: (at) => whiteboardMoveLaser(at),
      eraseAt: (at) => whiteboardEraseAt(at),
      addPage: () => whiteboardAddPage(),
      selectPage: (page) => whiteboardSelectPage(page),
      undo: () => whiteboardUndo(),
      redo: () => whiteboardRedo(),
      clearMine: () => whiteboardClearMine(),
      clearPage: () => whiteboardClearPage(),
    },

    ann: {
      state: () => getAnnotationState(),
      objects: () => annotationObjects(),
      setAllow: (v) => annotationSetAllow(v),
      clearViewers: () => annotationClearViewers(),
      drawRectStroke: () => annotationDrawRectStroke(),
      laserSweep: () => annotationLaserSweep(),
      toggleLayerVisible: (visible) => annotationToggleLayerVisible(visible),
      canvasRect: () => annotationCanvasRect(),
    },

    files: {
      offerFile: (name, bytes) => fileOfferFromHook(name, bytes),
      listOffers: () => fileListOffers(),
      download: (fileId) => fileDownload(fileId),
      cancel: (transferId) => fileCancel(transferId),
      sha256Hex: (bytes) => fileSha256Hex(bytes),
      chunkCount: (fileId) => fileChunkCount(fileId),
      observedChunks: () => fileObservedChunks(),
    },

    breakout: {
      state: () => getBreakoutState(),
      lastEvent: () => breakoutLastEvent(),
      helpQueue: () => breakoutHelpQueue(),
    },

    audioStats: async () => {
      const pub = await media.publisherConnection()?.getStats();
      const sub = await media.subscriberConnection()?.getStats();
      if (!pub && !sub) return null;
      const out = {
        outbound: [] as Array<{ packetsSent: number; bytesSent: number; audioLevel: number | null }>,
        inbound: [] as Array<{
          packetsReceived: number;
          bytesReceived: number;
          totalAudioEnergy: number;
          totalSamplesReceived: number;
          // The concealment evidence: a jitter-buffer gap the receiver papered
          // over is what the operator hears as crackle. `concealedSamples`
          // counts the samples fabricated, `silentConcealedSamples` the subset
          // that were silence (no energy), and `concealmentEvents` the number of
          // gaps, so a click-fest shows as many events, not one long one.
          concealedSamples: number;
          silentConcealedSamples: number;
          concealmentEvents: number;
          // Packets never received on this stream — a loss the jitter buffer
          // could not hide.
          packetsLost: number;
          // Playout-rate corrections toward the buffer target: the receiver
          // speeding samples up or slowing them down to rebuild depth, each an
          // audible micro-glitch that loss does not account for.
          insertedSamplesForDeceleration: number;
          removedSamplesForAcceleration: number;
          audioLevel: number | null;
          ssrc: number | null;
          // Chrome's playout jitter buffer: total seconds spent buffered and the
          // number of samples emitted, so their quotient is the receive-side
          // buffer depth (the latency hop no SDP setting of ours removes).
          jitterBufferDelay: number;
          jitterBufferEmittedCount: number;
        }>,
        elements: [] as Array<{
          id: string;
          tag: string;
          muted: boolean;
          paused: boolean;
          volume: number;
          readyState: number;
          kinds: string[];
          live: number;
        }>,
        receivers: [] as Array<{
          kind: string;
          mid: string | null;
          enabled: boolean;
          muted: boolean;
          readyState: string;
        }>,
      };
      pub?.forEach((report) => {
        if (report.type === "outbound-rtp" && report.kind === "audio")
          out.outbound.push({
            packetsSent: report.packetsSent ?? 0,
            bytesSent: report.bytesSent ?? 0,
            audioLevel: report.audioLevel ?? null,
          });
      });
      sub?.forEach((report) => {
        if (report.type === "inbound-rtp" && report.kind === "audio")
          out.inbound.push({
            packetsReceived: report.packetsReceived ?? 0,
            bytesReceived: report.bytesReceived ?? 0,
            // The real decode evidence: energy is accumulated from decoded
            // samples, so it cannot move without audio actually arriving.
            totalAudioEnergy: report.totalAudioEnergy ?? 0,
            totalSamplesReceived: report.totalSamplesReceived ?? 0,
            concealedSamples: report.concealedSamples ?? 0,
            silentConcealedSamples: report.silentConcealedSamples ?? 0,
            concealmentEvents: report.concealmentEvents ?? 0,
            packetsLost: report.packetsLost ?? 0,
            insertedSamplesForDeceleration: report.insertedSamplesForDeceleration ?? 0,
            removedSamplesForAcceleration: report.removedSamplesForAcceleration ?? 0,
            audioLevel: report.audioLevel ?? null,
            ssrc: report.ssrc ?? null,
            jitterBufferDelay: report.jitterBufferDelay ?? 0,
            jitterBufferEmittedCount: report.jitterBufferEmittedCount ?? 0,
          });
      });
      for (const el of document.querySelectorAll<HTMLMediaElement>("#tiles audio, #tiles video")) {
        const stream = el.srcObject as MediaStream | null;
        const tracks = stream?.getTracks() ?? [];
        out.elements.push({
          // Tiles report their wrapper's id; the audio element reports its own.
          id: el.tagName === "AUDIO" ? el.id : (el.closest("div")?.id ?? el.id),
          tag: el.tagName.toLowerCase(),
          muted: el.muted,
          paused: el.paused,
          volume: el.volume,
          readyState: el.readyState,
          kinds: tracks.map((track) => track.kind),
          live: tracks.filter((track) => track.readyState === "live").length,
        });
      }
      media.subscriberConnection()?.getTransceivers().forEach((transceiver) => {
        out.receivers.push({
          kind: transceiver.receiver.track.kind,
          mid: transceiver.mid,
          enabled: transceiver.receiver.track.enabled,
          muted: transceiver.receiver.track.muted,
          readyState: transceiver.receiver.track.readyState,
        });
      });
      return out;
    },

    pubStats: async () => {
      const stats = await media.publisherConnection()?.getStats();
      if (!stats) return null;
      const out: Array<{ rid: string | null; frames: number; keyFrames: number; bytes: number }> = [];
      stats.forEach((report) => {
        if (report.type === "outbound-rtp" && report.kind === "video")
          out.push({
            rid: report.rid ?? null,
            frames: report.framesEncoded ?? 0,
            // Keyframes actually produced by the encoder: the far end of a PLI.
            keyFrames: report.keyFramesEncoded ?? 0,
            bytes: report.bytesSent ?? 0,
          });
      });
      return out;
    },

    pubVideo: async () => {
      const stats = await media.publisherConnection()?.getStats();
      if (!stats) return null;
      const out: Array<{
        rid: string | null;
        ssrc: number | null;
        frames: number;
        framesSent: number;
        bytesSent: number;
        fps: number | null;
        targetBitrate: number | null;
        qualityLimitationReason: string | null;
        qualityLimitationDurations: {
          bandwidth: number | null;
          cpu: number | null;
          other: number | null;
          none: number | null;
        };
        nackCount: number;
        pliCount: number;
        retransmittedPacketsSent: number;
      }> = [];
      // Chrome's view of what the far end reports back. `reportsReceived` is a
      // *provisional* W3C member that Chrome does not implement, so it is null
      // when absent — never coerced to 0, which reads as "no RTCP arrived" and
      // is what a defaulted field nearly fooled this project into concluding.
      // The honest tell is `jitter`/`roundTripTime`/`packetsLost`: Chrome
      // populates those only from RTCP RR report blocks, so non-zero jitter
      // proves the far end's reports are arriving.
      const remoteInbound: Array<{
        ssrc: number | null;
        packetsLost: number;
        jitter: number | null;
        roundTripTime: number | null;
        reportsReceived: number | null;
        fractionLost: number | null;
      }> = [];
      // Chrome's own send-side estimate lives on the nominated candidate pair,
      // not on outbound-rtp. `availableOutgoingBitrate` is the number the
      // bitrate allocator is allowed to spend; `targetBitrate` on each encoding
      // is what it actually handed out.
      let bwe: {
        availableOutgoingBitrate: number | null;
        currentRoundTripTime: number | null;
        totalRoundTripTime: number | null;
        bytesSent: number | null;
      } | null = null;
      stats.forEach((report) => {
        if (report.type === "outbound-rtp" && report.kind === "video" && !report.isRemote)
          out.push({
            rid: report.rid ?? null,
            ssrc: report.ssrc ?? null,
            frames: report.framesEncoded ?? 0,
            // framesSent counts packets handed to the transport, so frames
            // encoded but never sent (queue drop) show up as a gap here.
            framesSent: report.framesSent ?? 0,
            bytesSent: report.bytesSent ?? 0,
            fps: report.framesPerSecond ?? null,
            // What the encoder is being *told* to aim for: a collapse here with a
            // high maxBitrate means the sender-side BWE, not the cap, is the limit.
            targetBitrate: report.targetBitrate ?? null,
            qualityLimitationReason: report.qualityLimitationReason ?? null,
            qualityLimitationDurations: {
              bandwidth: report.qualityLimitationDurations?.bandwidth ?? null,
              cpu: report.qualityLimitationDurations?.cpu ?? null,
              other: report.qualityLimitationDurations?.other ?? null,
              none: report.qualityLimitationDurations?.none ?? null,
            },
            nackCount: report.nackCount ?? 0,
            pliCount: report.pliCount ?? 0,
            retransmittedPacketsSent: report.retransmittedPacketsSent ?? 0,
          });
        if (report.type === "remote-inbound-rtp" && report.kind === "video")
          remoteInbound.push({
            ssrc: report.ssrc ?? null,
            packetsLost: report.packetsLost ?? 0,
            jitter: report.jitter ?? null,
            roundTripTime: report.roundTripTime ?? null,
            reportsReceived: report.reportsReceived ?? null,
            fractionLost: report.fractionLost ?? null,
          });
        if (report.type === "candidate-pair" && report.state === "succeeded" && report.nominated) {
          bwe = {
            availableOutgoingBitrate: report.availableOutgoingBitrate ?? null,
            currentRoundTripTime: report.currentRoundTripTime ?? null,
            totalRoundTripTime: report.totalRoundTripTime ?? null,
            bytesSent: report.bytesSent ?? null,
          };
        }
      });
      return { out, bwe, remoteInbound };
    },

    subStats: async () => {
      const stats = await media.subscriberConnection()?.getStats();
      if (!stats) return null;
      const video: Array<{
        frames: number;
        dropped: number;
        keyFrames: number;
        lost: number;
        packets: number;
        fps: number | null;
        w: number | null;
        h: number | null;
        ssrc: number | null;
      }> = [];
      let rtt: number | null = null;
      stats.forEach((report) => {
        if (report.type === "inbound-rtp" && report.kind === "video")
          video.push({
            frames: report.framesDecoded ?? 0,
            // Frames the jitter buffer threw away (vs. lost on the wire): the
            // difference between "never arrived" and "arrived and was dropped".
            dropped: report.framesDropped ?? 0,
            keyFrames: report.keyFramesDecoded ?? 0,
            lost: report.packetsLost ?? 0,
            packets: report.packetsReceived ?? 0,
            fps: report.framesPerSecond ?? null,
            // What the decoder is actually decoding (vs. what the <video> reports).
            w: report.frameWidth ?? null,
            h: report.frameHeight ?? null,
            ssrc: report.ssrc ?? null,
          });
        if (report.type === "candidate-pair" && report.nominated && report.currentRoundTripTime != null)
          rtt = report.currentRoundTripTime * 1000;
      });
      return { video, rtt };
    },

    tile: { addTile, setTileFlags, setTileLabel, removeTile },
  };
}

