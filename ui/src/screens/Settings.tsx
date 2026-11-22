import { useEffect, useState } from "react";

import { Icon, ICONS } from "../components/Icon";
import {
  formatSize,
  isDesktop,
  outputFolder,
  retention,
  retentionPreview,
  runRetention,
  setRetention,
} from "../lib/bridge";
import type { Policy, SweptByAge } from "../lib/types";

/**
 * The few things worth being able to change.
 *
 * Kept deliberately short: a settings screen is where features go to hide.
 * What is left says how long history keeps your files and where finished ones
 * land. The right-click menu, the clipboard key and the watched folders were
 * all about a desktop, and none of the three survives scoped storage.
 */
export function Settings({ onBack }: { onBack: () => void }) {
  const [policy, setPolicy] = useState<Policy | null>(null);
  const [wouldTake, setWouldTake] = useState<SweptByAge | null>(null);
  const [swept, setSwept] = useState<SweptByAge | null>(null);
  const [folder, setFolder] = useState("");

  useEffect(() => {
    if (!isDesktop()) return;
    retention()
      .then((saved) => {
        setPolicy(saved);
        retentionPreview(saved).then(setWouldTake).catch(() => setWouldTake(null));
      })
      .catch(() => setPolicy(null));
    outputFolder()
      .then((path) => setFolder(path ?? ""))
      .catch(() => setFolder(""));
  }, []);

  // Every change re-asks what it would take, so the number on screen always
  // describes the rule as it now stands rather than as it was.
  const changePolicy = async (patch: Partial<Policy>) => {
    if (!policy) return;
    const next = { ...policy, ...patch };
    setPolicy(next);
    setSwept(null);
    try {
      await setRetention(next);
      setWouldTake(await retentionPreview(next));
    } catch {
      setWouldTake(null);
    }
  };

  return (
    <div className="col grow scroll" style={{ gap: 22, paddingRight: 6 }}>
      <header className="row" style={{ gap: 16 }}>
        <button
          type="button"
          className="raised-sm icon-btn"
          aria-label="Back to all tools"
          onClick={onBack}
          style={{ width: 48, height: 48, borderRadius: 16 }}
        >
          <Icon path={ICONS.back} size={20} strokeWidth={2} />
        </button>
        <div className="col" style={{ gap: 2 }}>
          <span className="section-heading">This phone</span>
          <h1 className="display" style={{ fontSize: 26 }}>
            Settings
          </h1>
        </div>
      </header>

      <section
        className="raised col"
        style={{ borderRadius: "var(--r-panel)", padding: 24, gap: 14, maxWidth: 720 }}
      >
        <div className="row" style={{ gap: 16, justifyContent: "space-between", flexWrap: "wrap" }}>
          <div className="col" style={{ gap: 4, minWidth: 0 }}>
            <span style={{ fontSize: 15, fontWeight: 600 }}>Let history forget</span>
            <span
              style={{ fontSize: 12.5, color: "var(--text-subtle)", lineHeight: 1.6, maxWidth: 520 }}
            >
              Kitbox keeps a copy of everything that goes in and comes out. This drops the old
              ones by itself, at every start. Pinned entries are never touched — that is what
              pinning is for.
            </span>
          </div>
          <button
            type="button"
            className={policy?.enabled ? "pressed btn" : "raised-sm btn"}
            aria-pressed={!!policy?.enabled}
            disabled={!policy}
            onClick={() => changePolicy({ enabled: !policy?.enabled })}
            style={{
              minHeight: 46,
              minWidth: 128,
              color: policy?.enabled ? "var(--accent)" : undefined,
              fontWeight: policy?.enabled ? 700 : 500,
            }}
          >
            {policy?.enabled ? "On" : "Off"}
          </button>
        </div>

        {policy && (
          <>
            <Choice
              label="Older than"
              value={String(policy.days)}
              options={[
                ["30", "a month"],
                ["90", "three months"],
                ["365", "a year"],
              ]}
              onPick={(days) => changePolicy({ days: Number(days) })}
            />
            <Choice
              label="Drop"
              value={policy.scope}
              options={[
                ["intermediates", "the steps, not the results"],
                ["everything", "everything that old"],
              ]}
              onPick={(scope) => changePolicy({ scope: scope as Policy["scope"] })}
            />
            <span style={{ fontSize: 11.5, color: "var(--text-subtle)", lineHeight: 1.6 }}>
              {policy.scope === "intermediates"
                ? "A step is a copy something else was made from — the phone photo behind the compressed one. The end of each chain stays."
                : "Everything old enough goes, finished files included."}
            </span>

            <div className="pressed col" style={{ borderRadius: 16, padding: 14, gap: 8 }}>
              <span style={{ fontSize: 12.5, fontWeight: 600 }}>
                {swept
                  ? `Forgot ${swept.forgotten}, freeing ${formatSize(swept.freed)}.`
                  : wouldTake
                    ? wouldTake.forgotten === 0
                      ? "Right now this would take nothing."
                      : `Right now this would forget ${wouldTake.forgotten} ${
                          wouldTake.forgotten === 1 ? "copy" : "copies"
                        }, freeing ${formatSize(wouldTake.freed)}.`
                    : "…"}
              </span>
              {wouldTake && wouldTake.pinned > 0 && (
                <span style={{ fontSize: 11.5, color: "var(--text-subtle)" }}>
                  {wouldTake.pinned} pinned {wouldTake.pinned === 1 ? "entry is" : "entries are"} safe from it.
                </span>
              )}
              <button
                type="button"
                className="raised-sm btn"
                style={{ alignSelf: "flex-start", minHeight: 44 }}
                disabled={!wouldTake || wouldTake.forgotten === 0}
                onClick={async () => {
                  if (!policy) return;
                  const done = await runRetention(policy).catch(() => null);
                  if (done) {
                    setSwept(done);
                    setWouldTake(await retentionPreview(policy).catch(() => null));
                  }
                }}
              >
                Do it now
              </button>
            </div>
          </>
        )}
      </section>

      <section
        className="raised col"
        style={{ borderRadius: "var(--r-panel)", padding: 24, gap: 10, maxWidth: 720 }}
      >
        <span style={{ fontSize: 15, fontWeight: 600 }}>Where finished files go</span>
        <span style={{ fontSize: 12.5, lineHeight: 1.6 }}>
          Into your own storage, so a result turns up in Gallery and in Files
          by itself. Pictures are filed under{" "}
          <span style={{ fontWeight: 600 }}>Pictures / Kitbox</span> and
          documents under <span style={{ fontWeight: 600 }}>Download / Kitbox</span>.
          No permission is asked for and none is needed: an app may always hand
          over a file it made itself.
        </span>
        <span style={{ fontSize: 12.5, lineHeight: 1.6 }}>
          Every result also has a <span style={{ fontWeight: 600 }}>Share</span>{" "}
          button, for sending that one file straight to the app it was meant
          for without going looking for it first.
        </span>
        <span style={{ fontSize: 11.5, color: "var(--text-subtle)", lineHeight: 1.6 }}>
          Nothing is ever overwritten: a second run of the same file becomes
          <span style={{ fontWeight: 600 }}> photo-kitbox-2.jpg</span>.
        </span>
        <span style={{ fontSize: 11.5, color: "var(--text-subtle)", lineHeight: 1.6 }}>
          Kitbox keeps its own copy as well, which is what History and Share
          read: <span className="truncate">{folder || "…"}</span>
        </span>
      </section>
    </div>
  );
}

function Choice({
  label,
  value,
  options,
  onPick,
}: {
  label: string;
  value: string;
  options: [string, string][];
  onPick: (value: string) => void;
}) {
  return (
    <div className="col" style={{ gap: 7 }}>
      <span style={{ fontSize: 12.5, fontWeight: 600, color: "var(--text-muted)" }}>{label}</span>
      <div className="row" style={{ gap: 8, flexWrap: "wrap" }}>
        {options.map(([id, text]) => (
          <button
            key={id}
            type="button"
            aria-pressed={value === id}
            className={value === id ? "pressed" : "raised-sm"}
            onClick={() => onPick(id)}
            style={{
              borderRadius: 12,
              minHeight: 44,
              padding: "0 14px",
              fontSize: 12.5,
              fontWeight: value === id ? 700 : 500,
              color: value === id ? "var(--accent)" : undefined,
            }}
          >
            {text}
          </button>
        ))}
      </div>
    </div>
  );
}
