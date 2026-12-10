// Charts render to canvas, so colors cannot be CSS variables. This is the one
// place the home charts take their literal values from.
export const neutral = {
  line: "rgba(139, 148, 158, 0.32)",
  shadow: "rgba(139, 148, 158, 0.14)",
  empty: "rgba(139, 148, 158, 0.20)",
  border: "rgba(139, 148, 158, 0.10)",
};

export const green = "#40c463";

export const heatStops = ["#9be9a8", green, "#30a14e", "#216e39"];

export const tokenSeries = {
  input: "#0091ff",
  cacheRead: green,
  cacheWrite: "#3A62BA",
  output: "#E7B40B",
};