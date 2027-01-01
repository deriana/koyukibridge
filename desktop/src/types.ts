export interface PeerRecord {
  node_id: string;
  name: string;
  os: string;
  capabilities: string[];
  status: string;
}

export interface PeerPresence {
  node_id: string;
  state: string;
  path: string;
  rtt_ms: number | null;
  remote_addr: string | null;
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
}

export interface BridgeCaps {
  version: string;
  os: string;
  can_unlock: boolean;
  features: string[];
}

export interface FsEntry {
  name: string;
  is_dir: boolean;
  size: number;
  modified_unix: number;
}

export interface PhotoEntry {
  name: string;
  size: number;
  modified_unix: number;
}

export interface ClipHistoryEntry {
  text: string;
  ts_ms: number;
  source: string;
  is_otp: boolean;
  pinned: boolean;
}

export interface BridgeSettings {
  drop_dir: string;
  backup_dir: string;
  enable_clipboard: boolean;
  enable_clipboard_images: boolean;
  auto_otp: boolean;
  enable_notify: boolean;
  auto_backup_lan: boolean;
  auto_backup_peer: string | null;
  theme_sync: boolean;
}

export type TabId = "control" | "files" | "clipboard" | "screen" | "settings";
