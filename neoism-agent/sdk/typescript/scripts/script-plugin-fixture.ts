import { definePlugin } from "@neoism/plugin/script";

export default definePlugin({
  tools: [{
    id: "hello",
    description: "Greet someone",
    parameters: { type: "object", properties: { name: { type: "string" } }, required: ["name"] },
    execute({ name }: { name: string }) { return `Hello ${name}` }
  }]
})