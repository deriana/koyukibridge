// Pages about this device: SSH tunnels, automation rules and settings.
import { useEffect, useState } from "react";
import type { FormEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { confirm, open } from "@tauri-apps/plugin-dialog";
import type { AutomationRule, BridgeSettings, Ctx, PeerView } from "../types";
import { Btn, Icon, PageHead, SkeletonRows, Status, Toggle, osName, useLoad } from "../ui";

const FIRST_PORT = 2222;

function Snippet({ ctx, label, text }: { ctx: Ctx; label: string; text: string }) {
  const copy = () =>
    navigator.clipboard.writeText(text).then(
      () => ctx.notify("ok", "Copied command"),
      (err) => ctx.notify("err", `Copy failed: ${err}`),
    );
  return (
    <div className="tile" style={{ justifyContent: "flex-start" }}>
      <div className="between">
        <span className="sub">{label}</span>
        <Btn icon="content_copy" look="sm" onClick={copy}>
          Copy
        </Btn>
      </div>
      <code className="mono accent" style={{ overflowWrap: "anywhere" }}>
        {text}
      </code>
    </div>
  );
}

export function Terminal({ ctx }: { ctx: Ctx }) {
  const proxies = useLoad(true, () => invoke<Record<string, number>>("ssh_proxy_list"), []);
  const running = proxies.data ?? {};
  const alias = (p: PeerView) => `koyuki-${p.record.node_id}`;
  const act = async (command: string, args: Record<string, unknown>, done: string) => {
    await ctx.run(command, args, done);
    await proxies.reload();
  };
  const example = ctx.name || "<peer>";

  return (
    <>
      <PageHead title="Terminal & SSH" sub="Tunnels to the peer's own OpenSSH server · port 22 only, with your usual SSH keys">
        <Btn icon="refresh" onClick={proxies.reload}>
          Refresh tunnels
        </Btn>
      </PageHead>

      <section className="card flush">
        <div className="between">
          <h2>SSH peers</h2>
          <span className="mono sub">Target port: 22</span>
        </div>
        {ctx.peers.length === 0 ? (
          <div className="empty">No paired devices yet.</div>
        ) : (
          <table className="table">
            <thead>
              <tr>
                <th>Peer</th>
                <th>Status</th>
                <th>HostKeyAlias</th>
                <th className="end">Actions</th>
              </tr>
            </thead>
            <tbody>
              {ctx.peers.map((p, i) => {
                const peer = p.record.name;
                const port = running[peer];
                const online = p.presence.state === "online";
                const android = osName(p.record.os) === "android";
                return (
                  <tr key={p.record.node_id}>
                    <td className="mono">{peer}</td>
                    <td className={port ? "t-ok" : "sub"}>
                      {port ? `Proxy on 127.0.0.1:${port}` : android ? "No SSH server on Android" : online ? `Online (${p.presence.path})` : "Offline"}
                    </td>
                    <td className="mono sub" title={alias(p)}>
                      {android ? "-" : `${alias(p).slice(0, 15)}...`}
                    </td>
                    <td className="end">
                      {port ? (
                        <Btn look="md danger" onClick={() => act("ssh_proxy_stop", { peer }, `Stopped proxy for ${peer}`)}>
                          Stop proxy
                        </Btn>
                      ) : (
                        <Btn
                          look="md primary"
                          disabled={!online || android}
                          onClick={() => act("ssh_proxy_start", { peer, port: FIRST_PORT + i }, `Proxy for ${peer} is on port ${FIRST_PORT + i}`)}
                        >
                          {`Start proxy (-p ${FIRST_PORT + i})`}
                        </Btn>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </section>

      <section className="card">
        <h2>Connect</h2>
        <div className="cols even">
          {ctx.peers
            .filter((p) => running[p.record.name])
            .map((p) => (
              <Snippet
                key={p.record.node_id}
                ctx={ctx}
                label={`Through the running proxy to ${p.record.name}`}
                text={`ssh -p ${running[p.record.name]} -o HostKeyAlias=${alias(p)} <user>@127.0.0.1`}
              />
            ))}
          <Snippet ctx={ctx} label="Interactive session in one command" text={`koyukibridge ssh ${example}`} />
          <Snippet ctx={ctx} label="ProxyCommand for VS Code Remote-SSH and scp" text={`koyukibridge ssh-stdio ${example}`} />
        </div>
        <p className="sub">Proxies started here stop when Koyuki Bridge closes.</p>
      </section>
    </>
  );
}

const TRIGGERS: Record<AutomationRule["trigger"], string> = {
  lan_connected: "When a peer connects over LAN",
  otp_received: "When a one-time code arrives",
  drop_received: "When a Koyuki Drop finishes",
};

const RULE_EXAMPLE = `[
  {
    "name": "Drop arrival alert",
    "trigger": "drop_received",
    "enabled": true,
    "action": "notify",
    "title": "Koyuki Drop",
    "body": "A file has arrived"
  }
]`;

export function Automation({ ctx }: { ctx: Ctx }) {
  const rules = useLoad(true, () => invoke<AutomationRule[]>("list_rules"), []);
  const paths = useLoad(true, () => invoke<[string, string]>("get_paths"), []);
  const toggle = async (index: number, name: string, enabled: boolean) => {
    await ctx.run("set_rule_enabled", { index, name, enabled }, `${enabled ? "Enabled" : "Disabled"} ${name}`);
    await rules.reload();
  };

  return (
    <>
      <PageHead title="Automation" sub={`Rules for this device · ${paths.data?.[1] ?? "bridge-rules.json"}`}>
        <Btn icon="refresh" onClick={rules.reload}>
          Reload rules
        </Btn>
      </PageHead>

      <div className="cols even">
        <section className="card">
          <span className="sub">Supported triggers</span>
          <div className="row">
            {Object.keys(TRIGGERS).map((trigger) => (
              <span className="badge mono accent" key={trigger}>
                {trigger}
              </span>
            ))}
          </div>
        </section>
        <section className="card">
          <span className="sub">Supported actions</span>
          <div className="row">
            <span className="badge mono t-ok">notify</span>
            <span className="badge mono t-info">log</span>
          </div>
        </section>
      </div>

      {!rules.data?.length && (
        <section className="card">
          <Status load={rules} what="rules" empty="No rules yet. Create bridge-rules.json at the path above, for example:" />
          {rules.data && <pre className="clip mono">{RULE_EXAMPLE}</pre>}
        </section>
      )}
      {rules.data?.map((rule, i) => (
        <section className="card" key={`${i}-${rule.name}`}>
          <div className="between">
            <div className="stack truncate" style={{ gap: 4 }}>
              <div className="row">
                <h3>{rule.name}</h3>
                <span className={`badge ${rule.enabled ? "t-ok" : "sub"}`}>{rule.enabled ? "Enabled" : "Disabled"}</span>
              </div>
              <span className="sub truncate">
                {`${TRIGGERS[rule.trigger]}: ${rule.action === "notify" ? [rule.title, rule.body].filter(Boolean).join(", ") : rule.message}`}
              </span>
            </div>
            <div className="row nowrap">
              <span className="badge mono accent">{rule.trigger}</span>
              <Icon name="arrow_forward" size={16} className="sub" />
              <span className={`badge mono ${rule.action === "notify" ? "t-ok" : "t-info"}`}>{rule.action}</span>
              <Toggle on={rule.enabled} label={rule.name} onChange={(on) => toggle(i, rule.name, on)} />
            </div>
          </div>
        </section>
      ))}
    </>
  );
}

type Flag = NonNullable<{ [K in keyof BridgeSettings]: BridgeSettings[K] extends boolean ? K : never }[keyof BridgeSettings]>;

function Switch({ ctx, settings, flag, label, text }: { ctx: Ctx; settings: BridgeSettings; flag: Flag; label: string; text: string }) {
  return (
    <div className="between">
      <div>
        <h3>{label}</h3>
        <p className="sub">{`${text} (${flag})`}</p>
      </div>
      <Toggle on={settings[flag]} label={label} onChange={(on) => ctx.saveSetting(flag, String(on))} />
    </div>
  );
}

function FolderField({ ctx, value, setting, label }: { ctx: Ctx; value: string; setting: "drop_dir" | "backup_dir" | "scrcpy_dir"; label: string }) {
  const choose = async () => {
    const picked = await open({ directory: true, multiple: false, defaultPath: value || undefined });
    if (typeof picked === "string") ctx.saveSetting(setting, picked);
  };
  return (
    <label className="field-label">
      {`${label} (${setting})`}
      <div className="row nowrap">
        <input className="field mono" readOnly value={value} placeholder="PATH (auto)" title={value} />
        <Btn onClick={choose}>Change</Btn>
      </div>
    </label>
  );
}

export function Settings({ ctx }: { ctx: Ctx }) {
  const { settings } = ctx;
  const paths = useLoad(true, () => invoke<[string, string]>("get_paths"), []);
  const target = settings?.auto_backup_peer ?? "";
  const names = [...new Set([...ctx.peers.map((p) => p.record.name), target])].filter(Boolean);
  const [deviceName, setDeviceName] = useState(settings?.device_name ?? "");
  useEffect(() => {
    setDeviceName(settings?.device_name ?? "");
  }, [settings?.device_name]);
  const saveDeviceName = (e: FormEvent) => {
    e.preventDefault();
    ctx.saveSetting("device_name", deviceName.trim());
  };
  const clearAllData = async () => {
    const ok = await confirm(
      "Clear all local Timeline history, Device Chat messages, Clipboard history (including pinned), and Mirrored Notifications on this PC? Paired devices and settings are kept.",
      { title: "Clear everything", kind: "warning", okLabel: "Clear everything" },
    );
    if (ok) await ctx.run("clear_everything", {}, "Cleared all local history and notifications");
  };

  return (
    <>
      <PageHead title="Settings" sub="Saved to bridge.toml right away · the engine picks changes up on its next sync">
        <Btn icon="refresh" onClick={ctx.reloadSettings}>
          Reload
        </Btn>
      </PageHead>

      {!settings ? (
        <section className="card">
          <SkeletonRows count={4} />
        </section>
      ) : (
        <div className="cols even">
          <section className="card">
            <h2>General & notifications</h2>
            <div className="list">
              <form className="field-label" onSubmit={saveDeviceName}>
                This device name (device_name)
                <div className="row nowrap">
                  <input
                    className="field"
                    maxLength={64}
                    placeholder="System hostname (auto)"
                    value={deviceName}
                    onChange={(e) => setDeviceName(e.target.value)}
                  />
                  <Btn type="submit" look="primary">
                    Save
                  </Btn>
                  {settings.device_name && (
                    <Btn
                      onClick={() => {
                        setDeviceName("");
                        ctx.saveSetting("device_name", "");
                      }}
                    >
                      Reset
                    </Btn>
                  )}
                </div>
              </form>
              <label className="field-label">
                This device icon (device_kind)
                <select
                  className="field"
                  value={settings.device_kind ?? "auto"}
                  onChange={(e) => ctx.saveSetting("device_kind", e.target.value)}
                >
                  <option value="auto">Auto-detect (battery → Laptop, else Desktop)</option>
                  <option value="desktop">Desktop Monitor</option>
                  <option value="laptop">Laptop</option>
                </select>
              </label>
              <Switch ctx={ctx} settings={settings} flag="theme_sync" label="Theme sync" text="Accept theme.json palettes from koyukishell" />
              <Switch ctx={ctx} settings={settings} flag="enable_notify" label="Desktop notifications" text="Alerts for codes, drops and messages from peers" />
              <Switch ctx={ctx} settings={settings} flag="enable_remote_input" label="Remote input (Deck)" text="Allow touchpad, keyboard and shortcuts from paired phones" />
              <Switch ctx={ctx} settings={settings} flag="enable_screen_share" label="Share this screen to phone" text="Stream live H.264 video of the primary monitor to paired phones" />
            </div>
          </section>

          <section className="card">
            <h2>Clipboard</h2>
            <div className="list">
              <Switch ctx={ctx} settings={settings} flag="enable_clipboard" label="Clipboard sync" text="Share copied text with online peers" />
              <Switch ctx={ctx} settings={settings} flag="enable_clipboard_images" label="Clipboard images" text="Share copied PNG images up to 2 MiB" />
              <Switch ctx={ctx} settings={settings} flag="auto_otp" label="Auto-OTP extraction" text="Copy just the 4-8 digit code from short messages" />
            </div>
          </section>

          <section className="card">
            <h2>Backup & directories</h2>
            <Switch ctx={ctx} settings={settings} flag="auto_backup_lan" label="LAN photo auto-backup" text="Send new Pictures while the target peer is on LAN" />
            <div className="section">
              <label className="field-label">
                Auto-backup peer (auto_backup_peer)
                <select className="field mono" value={target} onChange={(e) => ctx.saveSetting("auto_backup_peer", e.target.value)}>
                  <option value="">Not set</option>
                  {names.map((name) => (
                    <option key={name}>{name}</option>
                  ))}
                </select>
              </label>
              <FolderField ctx={ctx} value={settings.drop_dir} setting="drop_dir" label="Drop folder" />
              <FolderField ctx={ctx} value={settings.backup_dir} setting="backup_dir" label="Photo backup folder" />
              <FolderField ctx={ctx} value={settings.scrcpy_dir ?? ""} setting="scrcpy_dir" label="scrcpy & adb folder" />
            </div>
          </section>

          <section className="card">
            <h2>Connection & runtime</h2>
            <div className="list">
              <div className="between">
                <span className="sub">Daemon</span>
                <span className="mono">koyukid --features bridge</span>
              </div>
              <div className="between">
                <span className="sub">IPC status</span>
                <span className={`mono ${ctx.ipcError ? "t-err" : "t-ok"}`}>{ctx.ipcError ? "Not reachable" : "Connected"}</span>
              </div>
              <div className="between">
                <span className="sub">Selected peer</span>
                <span className="mono truncate">
                  {ctx.peer ? `${ctx.name} (${ctx.online ? ctx.peer.presence.path : "offline"})` : "none"}
                </span>
              </div>
              <div className="between">
                <span className="sub">Config file</span>
                <span className="mono sub truncate" title={paths.data?.[0]}>
                  {paths.data?.[0] ?? "bridge.toml"}
                </span>
              </div>
            </div>
          </section>

          <section className="card">
            <h2>Data & privacy</h2>
            <p className="sub">
              Wipe all local Timeline history, Device Chat, Clipboard history (including pinned), and Mirrored Notifications on this PC. Your paired devices and settings stay intact.
            </p>
            <div className="row">
              <Btn icon="delete_sweep" look="danger" onClick={() => void clearAllData()}>
                Clear everything
              </Btn>
            </div>
          </section>
        </div>
      )}
    </>
  );
}
