// Enforce the presentation's seat limit at the existing preference writer as
// well. A publish can arrive late or omit hidden legacy seats.
export function agentDockSeatLimits() {
  return {
    name: "openrust-agent-dock-seat-limits",
    enforce: "pre" as const,
    transform(source: string, id: string) {
      if (!id.replaceAll("\\", "/").endsWith("/features/agent-dock/AgentDockHost.tsx")) return null;

      let code = source.replaceAll("\r\n", "\n");
      const replace = (original: string, replacement: string) => {
        const start = code.indexOf(original);
        if (start < 0 || code.indexOf(original, start + original.length) >= 0) {
          throw new Error("The OpenBot Agent Dock seat editor changed.");
        }
        code = code.slice(0, start) + replacement + code.slice(start + original.length);
      };

      const add = "    add(seat: AgentDockSeatRef) {";
      replace(add, `    canPinSeat(seat: AgentDockSeatRef) {
      return seated(seat) || seatRefs().length < AGENT_DOCK_LIMITS.seats;
    },
${add}`);
      for (const [kind, args] of [["add", "action.seat"], ["move", "action.seat, action.before"]]) {
        const handler = `dock.${kind}(${args});`;
        replace(handler, `if (dock.canPinSeat(action.seat)) ${handler}`);
      }
      return { code, map: null };
    },
  };
}
