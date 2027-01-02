export interface PeerRecord {
  node_id: string;
  name: string;
  // Systems koyukid does not know arrive as { other: "name" }.
  os: string | { other: string };
  capabilities: string[];
  status: string;
}

export interface PeerPresence {
  node_id: string;
  state: string;
  path: string;
  // koyukid omits these keys entirely when unknown, so they arrive as undefined, not null.
  rtt_ms?: number;
  remote_addr?: string;
  last_seen_unix: number;
}

export interface PeerView {
  record: PeerRecord;
  presence: PeerPresence;
}

export interface SysStats {
  os: string;
  hostname: string;
  cpu_info: string;
  ram_used_mb: number;
  ram_total_mb: number;
  disk_free_gb: number;
  disk_total_gb: number;
  battery_percent: number | null;
  gpu: string | null;
  device_kind?: "phone" | "laptop" | "desktop" | string;
}

export interface BridgeCaps {
  version: string;
  os: string;
  can_unlock: boolean;
  features: string[];
  device_kind?: "phone" | "laptop" | "desktop" | string;
}

export interface NowPlaying {
  active: boolean;
  playing: boolean;
  title: string;
  artist: string;
  album: string;
  app: string;
  position_ms: number;
  duration_ms: number;
  artwork_b64: string;
}

export interface PhoneControlStatus {
  ring_mode: "normal" | "vibrate" | "silent" | string;
  media_volume: number;
  ring_volume: number;
  dnd: boolean;
  brightness: number;
  flashlight: boolean;
  can_control_flashlight: boolean;
  accessibility_enabled: boolean;
}

export interface DeckTile {
  id: string;
  label: string;
  sub?: string;
  kind: "combo" | "media" | "app" | "url" | "lock";
  value: string;
  icon?: string;
}

export interface DeckPage {
  id: string;
  name: string;
  tiles: DeckTile[];
}

export interface ChatMessage {
  id: string;
  peer_node_id: string;
  peer_name: string;
  text: string;
  ts_ms: number;
  outgoing: boolean;
}

export interface TimelineEntry {
  id: string;
  kind: "file" | "folder" | "photo" | "chat" | "url" | "clipboard" | "power" | "ring" | "app" | string;
  direction: "in" | "out" | string;
  peer_node_id: string;
  peer_name: string;
  title: string;
  detail: string;
  bytes?: number;
  path?: string;
  ts_ms: number;
}

export interface PhotoAlbum {
  name: string;
  count: number;
}

export interface FsEntry {
  name: string;
  is_dir: boolean;
  size: number;
  modified_unix: number;
}

export interface PhotoEntry {
  name: string;
  // Tells photos with the same name apart; missing from peers that don't send it.
  id?: string;
  size: number;
  modified_unix: number;
  album?: string;
}

export interface PhoneAppEntry {
  package: string;
  label: string;
  icon: string;
}

export interface MirrorView {
  id: string;
  peer: string;
  label: string;
  app: string | null;
  low: boolean;
  port: number;
}

export interface ClipHistoryEntry {
  text: string;
  ts_ms: number;
  source: string;
  is_otp: boolean;
  pinned: boolean;
}

export interface MirroredNotif {
  key: string;
  app: string;
  package: string;
  title: string;
  body: string;
  category: string;
  can_reply: boolean;
  ts_ms: number;
  from_node_id: string;
  from_name: string;
}

export interface ActiveCall {
  key: string;
  app: string;
  caller: string;
  can_decline: boolean;
  from_node_id: string;
  from_name: string;
  ts_ms: number;
}

export interface BridgeSettings {
  drop_dir: string;
  backup_dir: string;
  enable_clipboard: boolean;
  enable_clipboard_images: boolean;
  auto_otp: boolean;
  enable_notify: boolean;
  enable_remote_input: boolean;
  enable_screen_share: boolean;
  auto_backup_lan: boolean;
  auto_backup_peer: string | null;
  theme_sync: boolean;
  scrcpy_dir: string | null;
  device_name: string | null;
  device_kind: string | null;
  peer_aliases: Record<string, string>;
  peer_wol_macs: Record<string, string[]>;
}

export type AutomationRule = {
  name: string;
  trigger: "lan_connected" | "otp_received" | "drop_received";
  enabled: boolean;
} & ({ action: "notify"; title: string; body: string } | { action: "log"; message: string });

export interface Transfer {
  id: number;
  name: string;
  direction: "up" | "down";
  state: "active" | "done" | "failed";
  detail: string;
}

export interface Shot {
  peer: string;
  url: string;
  at: number;
}

export type TabId =
  | "control"
  | "timeline"
  | "notifications"
  | "messages"
  | "photos"
  | "files"
  | "clipboard"
  | "screen"
  | "monitor"
  | "apps"
  | "deck"
  | "terminal"
  | "settings";

/** What every page gets from the app shell. */
export interface Ctx {
  peers: PeerView[];
  peer: PeerView | null;
  /** Name of the selected peer, empty when there is none. */
  name: string;
  online: boolean;
  isPhone: boolean;
  peerDeviceKind: "phone" | "laptop" | "desktop";
  ipcError: string | null;
  settings: BridgeSettings | null;
  saveSetting: (key: keyof BridgeSettings, value: string) => void;
  renamePeer: (nodeId: string, alias: string) => Promise<void>;
  peerDisplayName: (peer: PeerView) => string;
  reloadSettings: () => void;
  notify: (kind: "ok" | "err" | "info", text: string) => void;
  /** Invoke a command and report how it went. Resolves to false when it failed. */
  run: (command: string, args: Record<string, unknown>, done: string) => Promise<boolean>;
  transfers: Transfer[];
  track: (name: string, direction: Transfer["direction"], job: () => Promise<number>) => Promise<boolean>;
  sendFiles: (paths: string[]) => Promise<void>;
  pickAndSend: () => Promise<void>;
  pickAndSendFolder: () => Promise<void>;
  shot: Shot | null;
  setShot: (shot: Shot) => void;
  openPhoneMirror: () => void;
  go: (tab: TabId) => void;
}
