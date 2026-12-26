import { View, div } from "gpui-kit";
import { finishAgentCall, nextAgentCall, registerAgentTools } from "tabula";

const DAY = 24 * 60 * 60 * 1000;

function day(text) {
  const time = Date.parse(`${text}T00:00:00Z`);
  // JavaScript turns 2026-02-30 into 2 March.
  if (Number.isNaN(time) || new Date(time).toISOString().slice(0, 10) !== text) {
    throw new Error(`${text} is not a date like 2026-01-31`);
  }
  return time;
}

/** Counts Monday to Friday, with both days. */
function countWorkdays({ from, to, holidays }) {
  const [first, last] = [day(from), day(to)];
  if (last < first || last - first > 3660 * DAY) {
    throw new Error("`to` must be after `from`, and at most ten years later");
  }
  const free = new Set((holidays ?? []).map(day));
  let workdays = 0;
  for (let time = first; time <= last; time += DAY) {
    const weekday = new Date(time).getUTCDay();
    if (weekday !== 0 && weekday !== 6 && !free.has(time)) workdays += 1;
  }
  return { from, to, workdays };
}

const date = { type: "string", description: "A date such as 2026-01-31" };
const tools = {
  count_workdays: {
    description: "Counts the days from Monday to Friday between two dates, including both.",
    parameters: {
      type: "object",
      properties: { from: date, to: date, holidays: { type: "array", items: date } },
      required: ["from", "to"],
    },
    run: countWorkdays,
  },
};

async function serve() {
  for (;;) {
    const call = await nextAgentCall();
    try {
      finishAgentCall(call.id, await tools[call.tool].run(call.arguments));
    } catch (error) {
      finishAgentCall(call.id, String(error.message ?? error), true);
    }
  }
}

registerAgentTools(
  Object.entries(tools).map(([name, { description, parameters }]) => ({
    name,
    description,
    parameters,
  })),
);
serve();

export default class AgentTools extends View {
  render() {
    return div().p_4().child("Offers `count_workdays` to the agent.");
  }
}
