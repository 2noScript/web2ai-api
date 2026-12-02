import { describe, expect, test } from "bun:test";
import { resolve } from "node:path";
import OpenAI from "openai";
import fixture from "../fixtures/tool_calling.json";

const binary = process.env.WEB2AI_CONTRACT_BIN ?? resolve(import.meta.dir, "../../desktop/src-tauri/target/debug/contract_gateway");
function client(replies: unknown[], apiKey = "contract-test-key") {
  let queue = replies.map((r) => typeof r === "string" ? r : JSON.stringify(r));
  return new OpenAI({
    baseURL: "http://contract.local/v1", apiKey, maxRetries: 0,
    fetch: async (url, init) => {
      const headers = Object.fromEntries(new Headers(init?.headers).entries());
      const result = Bun.spawnSync({ cmd: [binary], stdin: Buffer.from(JSON.stringify({ body: JSON.parse(String(init?.body)), replies: queue, headers, path: new URL(String(url)).pathname }) + "\n") });
      queue = [];
      if (result.exitCode !== 0) throw new Error(result.stderr.toString());
      const res = JSON.parse(result.stdout.toString());
      return new Response(res.body, { status: res.status, headers: res.headers });
    },
  });
}
const tools = fixture.tools as OpenAI.Chat.Completions.ChatCompletionTool[];
const base = { model: "deepseek:deepseek-chat", messages: [fixture.user] as OpenAI.Chat.Completions.ChatCompletionMessageParam[], tools };

describe("OpenAI Node tool calling through real Axum router (scripted upstream)", () => {
  test("client-defined tool with an arbitrary name and schema is preserved", async () => {
    const name = `my_inventory_${crypto.randomUUID().replaceAll("-", "")}`;
    const args = {warehouse:7,sku:"ABC"};
    const suppliedTools: OpenAI.Chat.Completions.ChatCompletionTool[] = [{type:"function",function:{
      name, description:"Tool provided by this client, executed by my local app.", strict:true,
      parameters:{type:"object",properties:{warehouse:{type:"integer"},sku:{type:"string"}},required:["warehouse","sku"],additionalProperties:false},
    }}];
    const reply = {kind:"tool_calls",calls:[{name,arguments:args}]};
    const result = await client([reply]).chat.completions.create({...base,tools:suppliedTools});
    const call = result.choices[0].message.tool_calls![0];
    if (call.type !== "function") throw new Error("expected function");
    expect(call.function.name).toBe(name);
    expect(JSON.parse(call.function.arguments)).toEqual(args);
  });
  test("SDK round trip: call, tool result, final answer without tools", async () => {
    const first = await client([fixture.call]).chat.completions.create(base);
    expect(first.choices[0].finish_reason).toBe("tool_calls");
    const message = first.choices[0].message;
    expect(message.content).toBeNull();
    const call = message.tool_calls![0];
    if (call.type !== "function") throw new Error("expected function");
    expect(JSON.parse(call.function.arguments)).toEqual({path:"data.json"});
    const final = await client([fixture.final]).chat.completions.create({ model: base.model, messages: [...base.messages, message, {role:"tool", tool_call_id:call.id, content:'{"total":3}'}] });
    expect(final.choices[0].message.content).toBe(fixture.final.content);
    expect(final.choices[0].finish_reason).toBe("stop");
  });
  test("stream reconstructs multiple calls with Unicode and stable IDs", async () => {
    const path = 'tệp\\"\n'.repeat(30);
    const reply = {kind:"tool_calls",calls:[{name:"read_file",arguments:{path}},{name:"read_file",arguments:{path:"b"}}]};
    const stream = await client([reply]).chat.completions.create({...base, stream:true});
    const calls = new Map<number, {id:string; name:string; arguments:string}>();
    let finish: string | null = null;
    const responseIds = new Set<string>();
    for await (const chunk of stream) {
      responseIds.add(chunk.id);
      const choice = chunk.choices[0];
      if (choice.finish_reason) finish = choice.finish_reason;
      for (const delta of choice.delta.tool_calls ?? []) {
        const call = calls.get(delta.index) ?? {id:"",name:"",arguments:""};
        call.id ||= delta.id ?? ""; call.name ||= delta.function?.name ?? "";
        call.arguments += delta.function?.arguments ?? "";
        calls.set(delta.index, call);
      }
    }
    expect(responseIds.size).toBe(1);
    expect(finish).toBe("tool_calls");
    expect(calls.size).toBe(2);
    expect(calls.get(0)!.id).not.toBe(calls.get(1)!.id);
    expect(JSON.parse(calls.get(0)!.arguments).path).toBe(path);
  });
  test("none and required/named choice work", async () => {
    expect((await client([fixture.final]).chat.completions.create({...base,tool_choice:"none"})).choices[0].finish_reason).toBe("stop");
    for (const tool_choice of ["required", {type:"function",function:{name:"read_file"}}] as const) {
      const response = await client([fixture.call]).chat.completions.create({...base,tool_choice});
      expect(response.choices[0].finish_reason).toBe("tool_calls");
    }
  });
  test("invalid choice returns SDK BadRequestError with param", async () => {
    try {
      await client([]).chat.completions.create({...base,tool_choice:{type:"function",function:{name:"missing"}}});
      throw new Error("request should fail");
    } catch(error) {
      expect(error).toBeInstanceOf(OpenAI.BadRequestError);
      expect((error as OpenAI.APIError).param).toBe("tool_choice");
    }
  });
  test("invalid API key returns SDK AuthenticationError", async () => {
    await expect(Promise.resolve(client([], "invalid-key").chat.completions.create(base))).rejects.toBeInstanceOf(OpenAI.AuthenticationError);
  });
  test("invalid generated schema retries once then returns SDK error", async () => {
    const bad = {kind:"tool_calls",calls:[{name:"read_file",arguments:{path:42}}]};
    const recovered = await client([bad, fixture.call]).chat.completions.create(base);
    expect(recovered.choices[0].finish_reason).toBe("tool_calls");
    await expect(Promise.resolve(client([bad,bad]).chat.completions.create({...base,stream:true}))).rejects.toBeInstanceOf(OpenAI.InternalServerError);
  });
  test("parallel false rejects multiple generated calls", async () => {
    const many = {...fixture.call, calls:[...fixture.call.calls,...fixture.call.calls]};
    await expect(Promise.resolve(client([many,many]).chat.completions.create({...base,parallel_tool_calls:false}))).rejects.toBeInstanceOf(OpenAI.InternalServerError);
  });
});
