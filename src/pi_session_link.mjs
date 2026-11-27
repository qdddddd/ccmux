export default function (pi) {
  const pane = process.env.TMUX_PANE;
  if (!process.env.TMUX || !/^%\d+$/.test(pane ?? "")) return;

  let reported;
  async function reportSession(_event, ctx) {
    const path = ctx.sessionManager.getSessionFile();
    if (
      path === reported ||
      !path?.startsWith("/") ||
      !path.endsWith(".jsonl") ||
      /[\u0000-\u001f\u007f-\u009f]/u.test(path)
    ) return;

    const result = await pi.exec(
      "tmux",
      ["set-option", "-p", "-t", pane, "@ccmux_pi_session", path],
      { timeout: 2000 },
    );
    if (result.code === 0) reported = path;
  }

  pi.on("session_start", reportSession);
  pi.on("before_agent_start", reportSession);
}
