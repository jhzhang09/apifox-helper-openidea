const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const { JSDOM } = require("jsdom");
const html = fs.readFileSync("src/panel.html", "utf8");
function panel(initial) {
  initial ??= {
    op: "config",
    projectRoot: "/project",
    config: {},
    tokenSet: false,
  };
  const sent = [];
  const rawSent = [];
  let receive;
  let inFlight = false;
  let contextTick;
  let clock = Date.now();
  let boundRoot = initial?.projectRoot ?? "/project";
  const source = initial
    ? html.replace(
        '"__APIFOX_CONFIG__"',
        JSON.stringify(initial).replaceAll("<", "\\u003c"),
      )
    : html;
  const dom = new JSDOM(source, {
    runScripts: "dangerously",
    beforeParse(w) {
      w.Date.now = () => clock;
      w.setInterval = (fn) => {
        contextTick = fn;
        return 1;
      };
      w.openidea = {
        postMessage(s) {
          const value = JSON.parse(s);
          rawSent.push(value);
          inFlight = true;
          const { projectRoot, clientId, requestId, ...action } = value;
          sent.push(action);
        },
        onMessage(fn) {
          receive = fn;
        },
      };
    },
  });
  return {
    dom,
    window: dom.window,
    $: (id) => dom.window.document.getElementById(id),
    sent,
    rawSent,
    tickContext: () => contextTick(),
    advanceClock: (ms) => {
      clock += ms;
    },
    receive: (v) => receive(JSON.stringify(v)),
    reply: (v) => {
      // 旧测试用 scan 回复直接建立界面样例，这里补上真实的扫描请求。
      if (v.op === "scan" && !inFlight) {
        dom.window.document.getElementById("scan").click();
        sent.pop();
      }
      const request = rawSent.at(-1);
      inFlight = false;
      if (v.projectRoot !== undefined) boundRoot = v.projectRoot;
      receive(
        JSON.stringify({
          clientId: request?.clientId,
          requestId: request?.requestId,
          projectRoot: boundRoot,
          ...v,
        }),
      );
    },
  };
}
const operation = {
  operationId: "stable-users-get",
  summary: "用户详情",
  parameters: [
    { name: "id", in: "query", schema: { type: "integer", default: 1 } },
  ],
  responses: {
    200: {
      description: "成功",
      content: {
        "application/json": { schema: { $ref: "#/components/schemas/Result" } },
      },
    },
  },
  requestBody: {
    content: {
      "application/json": { schema: { $ref: "#/components/schemas/User" } },
    },
  },
};
const doc = {
  components: {
    schemas: {
      Result: {
        type: "object",
        properties: { payload: { $ref: "#/components/schemas/User" } },
      },
      User: {
        type: "object",
        properties: {
          name: { type: "string" },
          address: { $ref: "#/components/schemas/Address" },
          parent: { $ref: "#/components/schemas/User" },
        },
      },
      Address: { type: "object", properties: { city: { type: "string" } } },
    },
  },
};
const exp = {
  document: doc,
  warnings: [],
  endpoints: [
    {
      method: "GET",
      path: "/users",
      file: "Api.java",
      line: 3,
      handler: "Api.get",
      operation,
    },
  ],
};

test("切换同步服务器清空关联 ID，查询使用新地址，清空地址切回公网", () => {
  const state = localState("/project", "42");
  state.config.private_api_url = "https://first.example";
  state.config.branch = 7;
  const p = panel(state);
  const address = p.$("private_api_url");
  for (const value of ["https://second.example/gateway", ""]) {
    address.value = value;
    address.dispatchEvent(new p.window.Event("input"));
    assert.equal(p.$("project_id").value, "");
    assert.equal(p.$("branch").value, "");
    p.$("load-projects").click();
    assert.deepEqual(p.sent.at(-1), {
      op: "list-projects",
      private_api_url: value,
    });
    p.reply({ op: "projects", projects: [] });
  }
});

test("生成测试数据填充嵌套请求模型及参数，保留已有输入且不发送", () => {
  const p = panel();
  const exported = structuredClone(exp);
  const endpoint = exported.endpoints[0];
  endpoint.path = "/users/{userId}";
  endpoint.operation.parameters.push(
    {
      in: "path",
      name: "userId",
      schema: { type: "integer", minimum: 4, maximum: 4 },
    },
    { in: "query", name: "name", schema: { type: "string" } },
  );
  p.reply({ op: "scan", export: exported });
  p.$("url").value = "https://local.test/users/{userId}?id=123&name=";
  p.$("headers").value = '{"Authorization":"local"}';
  const sent = p.sent.length;
  p.$("generate-debug").click();
  const body = JSON.parse(p.$("body").value);
  assert.ok(body.name && body.address.city);
  assert.equal(body.parent, null);
  assert.match(
    p.$("url").value,
    /^https:\/\/local\.test\/users\/4\?id=123&name=.+/,
  );
  assert.equal(p.$("headers").value, '{"Authorization":"local"}');
  assert.equal(p.sent.length, sent);
  p.$("reset-debug").click();
  assert.equal(JSON.parse(p.$("body").value).name, "");
});

function localState(root, id) {
  return {
    op: "config",
    projectRoot: root,
    config: {
      project_id: id,
      project_name: "远端" + id,
      team_name: "团队" + id,
      title: "文档" + id,
      base_url: "http://localhost:" + id,
    },
    tokenSet: true,
  };
}
function persistedState(
  root,
  id,
  label,
  time = Date.UTC(2026, 10, 18, 1, 2, 3),
) {
  const state = localState(root, id);
  const value = JSON.parse(JSON.stringify(exp));
  value.endpoints[0].operation.summary = label;
  state.snapshot = {
    version: 1,
    projectRoot: root,
    scannedAtMs: time,
    export: value,
  };
  return state;
}
test("关闭页面后重建面板直接恢复持久化结果与扫描时间，并明确标记缓存", () => {
  const state = persistedState("/A", "8001", "A持久化接口");
  const first = panel(state);
  assert.match(first.$("list").textContent, /A持久化接口/);
  first.window.close();
  const reopened = panel(state);
  assert.equal(reopened.sent.length, 0);
  assert.match(reopened.$("list").textContent, /A持久化接口/);
  assert.match(reopened.$("model").textContent, /payload/);
  assert.match(reopened.$("scan-time").textContent, /上次扫描：.*2026/);
  assert.match(
    reopened.$("scan-time").textContent,
    /缓存快照.*源码可能已变化.*上传前自动重新扫描校验/,
  );
  assert.equal(reopened.$("scan-time").classList.contains("hidden"), false);
  context(reopened, reopened.$("list").querySelector("[data-endpoint]"));
  action(reopened, "upload");
  assert.equal(reopened.rawSent.at(-1).projectRoot, "/A");
  assert.deepEqual(reopened.rawSent.at(-1).selected, ["stable-users-get"]);
  assert.equal(reopened.rawSent.at(-1).document, undefined);
  reopened.window.close();
});
test("真实页面通过初始化消息加载快照，不在 HTML 中嵌入大份扫描文档", () => {
  const state = localState("/A", "8001");
  state.snapshotAvailable = true;
  const p = panel(state);
  assert.equal(p.sent.at(-1).op, "init");
  assert.equal(p.$("scan").disabled, true);
  p.reply(persistedState("/A", "8001", "磁盘快照接口"));
  assert.match(p.$("list").textContent, /磁盘快照接口/);
  assert.match(p.$("scan-time").textContent, /上次扫描/);
  assert.equal(p.$("scan").disabled, false);
  p.window.close();
});
test("切换到另一项目恢复它自己的磁盘快照，切回不串用结果和时间", () => {
  const a = persistedState("/A", "8001", "A持久化接口"),
    b = persistedState("/B", "8002", "B持久化接口", Date.UTC(2026, 10, 17));
  const p = panel(a);
  const aTime = p.$("scan-time").textContent;
  changeLocalProject(p, b);
  assert.match(p.$("list").textContent, /B持久化接口/);
  assert.doesNotMatch(p.$("list").textContent, /A持久化接口/);
  assert.notEqual(p.$("scan-time").textContent, aTime);
  changeLocalProject(p, a);
  assert.match(p.$("list").textContent, /A持久化接口/);
  assert.equal(p.$("scan-time").textContent, aTime);
  p.window.close();
});
test("忽略其他根目录的快照，损坏快照说明可见且配置仍能回填", () => {
  const state = persistedState("/A", "8001", "A持久化接口");
  state.snapshot.projectRoot = "/B";
  state.snapshotError = "扫描快照损坏，请重新扫描";
  const p = panel(state);
  assert.equal(p.$("project_id").value, "8001");
  assert.equal(p.$("list").querySelectorAll("[data-endpoint]").length, 0);
  assert.equal(p.$("scan-time").classList.contains("hidden"), true);
  assert.match(p.$("status").textContent, /快照损坏/);
  p.window.close();
});
test("新扫描更新时间，迟到的旧快照不覆盖新结果，保存失败明确提示", () => {
  const state = persistedState("/A", "8001", "上次接口");
  const p = panel(state);
  p.$("scan").click();
  const request = p.rawSent.at(-1);
  const value = JSON.parse(JSON.stringify(exp));
  value.endpoints[0].operation.summary = "新的接口";
  p.receive({
    ...request,
    op: "scan",
    export: value,
    scannedAtMs: state.snapshot.scannedAtMs + 60000,
    snapshotSaved: true,
  });
  assert.match(p.$("scan-time").textContent, /^扫描时间/);
  assert.doesNotMatch(p.$("scan-time").textContent, /缓存快照/);
  p.$("settings-toggle").click();
  p.reply(state);
  assert.match(p.$("list").textContent, /新的接口/);
  p.$("scan").click();
  const next = p.rawSent.at(-1);
  p.receive({
    ...next,
    op: "scan",
    export: value,
    scannedAtMs: state.snapshot.scannedAtMs + 120000,
    snapshotSaved: false,
    snapshotError: "storage is limited",
  });
  assert.match(
    p.$("status").textContent,
    /本次结果未持久化.*storage is limited/,
  );
  assert.match(p.$("scan-time").textContent, /结果未保存/);
  assert.match(p.$("list").textContent, /新的接口/);
  p.window.close();
});
function changeLocalProject(p, state) {
  p.tickContext();
  const probe = p.rawSent.at(-1);
  assert.equal(probe.op, "context");
  p.receive({
    ...state,
    clientId: probe.clientId,
    requestId: probe.requestId,
    contextChanged: true,
  });
}
function scanLocal(p, label) {
  p.$("scan").click();
  const request = p.rawSent.at(-1);
  const value = JSON.parse(JSON.stringify(exp));
  value.endpoints[0].operation.summary = label;
  p.receive({ ...request, op: "scan", export: value });
  return request;
}
test("A 扫描后切到未扫描 B，清空树、模型、调试和旧菜单，切回恢复 A", () => {
  const a = localState("/projects/A", "8001"),
    b = localState("/projects/B", "8002");
  const p = panel(a);
  scanLocal(p, "A独有接口");
  p.$("url").value = "http://localhost:8001/edited";
  p.$("body").value = "A 请求体";
  p.$("response").textContent = "A 响应";
  context(p, p.$("list").querySelector("[data-endpoint]"));
  changeLocalProject(p, b);
  assert.equal(p.$("list").querySelectorAll("[data-endpoint]").length, 0);
  assert.equal(p.$("count").textContent, "0 个接口");
  assert.doesNotMatch(p.$("model").textContent, /payload/);
  assert.equal(p.$("json").textContent, "");
  assert.equal(p.$("url").value, "");
  assert.equal(p.$("body").value, "");
  assert.equal(p.$("response").textContent, "尚未发送请求");
  assert.equal(p.$("context-menu").classList.contains("hidden"), true);
  assert.equal(p.$("project_id").value, "8002");
  assert.match(p.$("status").textContent, /尚未扫描/);
  scanLocal(p, "B独有接口");
  assert.match(p.$("list").textContent, /B独有接口/);
  changeLocalProject(p, a);
  assert.match(p.$("list").textContent, /A独有接口/);
  assert.doesNotMatch(p.$("list").textContent, /B独有接口/);
  assert.equal(p.$("url").value, "http://localhost:8001/edited");
  assert.equal(p.$("body").value, "A 请求体");
  assert.equal(p.$("response").textContent, "A 响应");
  assert.equal(p.$("project_id").value, "8001");
  changeLocalProject(p, b);
  assert.match(p.$("list").textContent, /B独有接口/);
  assert.equal(p.$("project_id").value, "8002");
  p.window.close();
});
test("未保存配置和搜索词只恢复到各自本地项目", () => {
  const a = localState("/A", "8001"),
    b = localState("/B", "8002");
  const p = panel(a);
  scanLocal(p, "A接口");
  p.$("title").value = "A未保存标题";
  p.$("title").dispatchEvent(new p.window.Event("input"));
  p.$("search").value = "A接口";
  p.$("search").dispatchEvent(new p.window.Event("input"));
  changeLocalProject(p, b);
  assert.equal(p.$("search").value, "");
  assert.equal(p.$("title").value, "文档8002");
  changeLocalProject(p, a);
  assert.equal(p.$("title").value, "A未保存标题");
  assert.equal(p.$("search").value, "A接口");
  p.$("save-config").click();
  assert.equal(p.rawSent.at(-1).projectRoot, "/A");
  assert.equal(p.rawSent.at(-1).config.title, "A未保存标题");
  p.window.close();
});
test("切换项目后丢弃旧扫描及旧调试回复，不解锁当前项目请求", () => {
  const a = localState("/A", "8001"),
    b = localState("/B", "8002");
  const p = panel(a);
  p.$("scan").click();
  const oldScan = p.rawSent.at(-1);
  changeLocalProject(p, b);
  p.$("scan").click();
  const newScan = p.rawSent.at(-1);
  p.receive({ ...oldScan, op: "scan", export: exp });
  assert.equal(p.$("scan").disabled, true);
  assert.equal(p.$("count").textContent, "0 个接口");
  p.receive({ ...newScan, op: "scan", export: exp });
  p.$("send").click();
  const oldDebug = p.rawSent.at(-1);
  changeLocalProject(p, a);
  p.receive({
    ...oldDebug,
    op: "response",
    response: { status: 200, body: "B的响应" },
  });
  assert.equal(p.$("response").textContent, "尚未发送请求");
  // 即使再次回到 A，第一轮请求也不能污染新状态。
  p.receive({ ...oldScan, op: "scan", export: exp });
  assert.equal(p.$("count").textContent, "0 个接口");
  p.window.close();
});
test("同项目的其他窗口消息和同项目已过期请求均被丢弃", () => {
  const p = panel(localState("/A", "8001"));
  p.$("scan").click();
  const request = p.rawSent.at(-1);
  p.receive({
    ...request,
    clientId: "another-window",
    op: "scan",
    export: exp,
  });
  assert.equal(p.$("scan").disabled, true);
  assert.equal(p.$("list").querySelectorAll("[data-endpoint]").length, 0);
  p.receive({ ...request, op: "scan", export: exp });
  const message = p.$("status").textContent;
  p.receive({ ...request, op: "error", message: "旧错误" });
  assert.equal(p.$("status").textContent, message);
  p.window.close();
});
test("同项目上下文探测不清空结果或解除扫描锁，关闭项目清空结果", () => {
  const p = panel(localState("/A", "8001"));
  scanLocal(p, "A接口");
  p.$("scan").click();
  p.tickContext();
  const probe = p.rawSent.at(-1);
  p.receive({ ...probe, op: "context" });
  assert.match(p.$("list").textContent, /A接口/);
  assert.equal(p.$("scan").disabled, true);
  changeLocalProject(p, { ...localState(null, ""), tokenSet: false });
  assert.equal(p.$("count").textContent, "0 个接口");
  assert.match(p.$("status").textContent, /请先打开项目/);
  p.window.close();
});
test("窗口激活会主动探测项目，旧页面操作被宿主拒绝时切换并清空", () => {
  const p = panel(localState("/A", "8001"));
  scanLocal(p, "A接口");
  p.window.dispatchEvent(new p.window.Event("focus"));
  const probe = p.rawSent.at(-1);
  assert.equal(probe.op, "context");
  p.receive({ ...probe, op: "context" });
  p.$("scan").click();
  const request = p.rawSent.at(-1);
  p.receive({
    ...request,
    ...localState("/B", "8002"),
    contextChanged: true,
    message: "已阻止旧面板动作",
  });
  assert.equal(p.$("project_id").value, "8002");
  assert.equal(p.$("count").textContent, "0 个接口");
  assert.equal(p.$("scan").disabled, false);
  p.window.close();
});
test("切换项目丢失探测回复时能重新检测，迟到的前次探测不会切回旧项目", () => {
  const p = panel(localState("/A", "8001"));
  scanLocal(p, "A接口");
  p.tickContext();
  const lost = p.rawSent.at(-1);
  p.tickContext();
  assert.equal(p.rawSent.at(-1).requestId, lost.requestId);
  p.advanceClock(3001);
  p.tickContext();
  const retry = p.rawSent.at(-1);
  assert.notEqual(retry.requestId, lost.requestId);
  p.receive({
    ...localState("/B", "8002"),
    clientId: retry.clientId,
    requestId: retry.requestId,
  });
  assert.equal(p.$("project_id").value, "8002");
  p.receive({
    ...localState("/A", "8001"),
    clientId: lost.clientId,
    requestId: lost.requestId,
  });
  assert.equal(p.$("project_id").value, "8002");
  assert.equal(p.$("count").textContent, "0 个接口");
  p.window.close();
});
test("模型预览展开嵌套对象并终止循环引用", () => {
  const p = panel();
  p.reply({ op: "scan", export: exp });
  assert.match(p.$("model").textContent, /payload/);
  assert.match(p.$("model").textContent, /address/);
  assert.match(p.$("model").textContent, /city/);
  assert.match(p.$("model").textContent, /↻/);
  p.dom.window.close();
});
test("根据模型生成请求体，选择稳定标识并传递扫描范围", () => {
  const p = panel();
  p.reply({
    op: "config",
    config: { base_url: "http://localhost:8080" },
    tokenSet: false,
  });
  p.$("scan").click();
  p.reply({ op: "scan", export: exp });
  assert.equal(JSON.parse(p.$("body").value).address.city, "");
  assert.equal(JSON.parse(p.$("body").value).parent, null);
  context(p, p.$("list").querySelector("[data-endpoint]"));
  action(p, "upload");
  assert.deepEqual(p.sent.at(-1), {
    op: "upload",
    scope: "project",
    selected: ["stable-users-get"],
  });
  p.dom.window.close();
});
test("扫描固定整个项目，没有范围选择框，重新扫描关闭旧菜单", () => {
  const p = panel();
  assert.equal(p.$("scope"), null);
  assert.equal(p.$("scan").parentElement, p.$("search").parentElement);
  p.$("scan").click();
  assert.deepEqual(p.sent.at(-1), { op: "scan", scope: "project" });
  assert.equal(p.$("scan").disabled, true);
  p.reply({ op: "error", message: "源码未闭合" });
  assert.equal(p.$("scan").disabled, false);
  p.reply({ op: "scan", export: exp });
  context(p, p.$("list").querySelector("[data-endpoint]"));
  p.$("scan").click();
  assert.equal(p.$("context-menu").classList.contains("hidden"), true);
  assert.equal(p.sent.at(-1).scope, "project");
  p.dom.window.close();
});
test("接口名称以文本渲染，防止源码注释注入 HTML", () => {
  const p = panel();
  const e = JSON.parse(JSON.stringify(exp));
  e.endpoints[0].operation.summary =
    '<img src=x onerror="window.injected=true">';
  p.reply({ op: "scan", export: e });
  assert.equal(p.window.document.querySelectorAll("img").length, 0);
  assert.equal(p.window.injected, undefined);
  p.dom.window.close();
});
test("结构提示折叠展示，不把全部信息堆入错误栏", () => {
  const p = panel();
  const e = JSON.parse(JSON.stringify(exp));
  e.notices = [
    "R 未指定泛型参数 T，保留开放结构",
    "AjaxResult 动态字段按 additionalProperties 保留",
  ];
  p.reply({ op: "scan", export: e });
  assert.equal(p.$("diagnostics").open, false);
  assert.equal(p.$("diagnostics").classList.contains("hidden"), false);
  assert.match(p.$("diagnostic-summary").textContent, /2 条结构提示/);
  assert.equal(p.$("status").classList.contains("error"), false);
  assert.doesNotMatch(p.$("status").textContent, /additionalProperties/);
  assert.equal(p.$("diagnostic-list").children.length, 2);
  p.dom.window.close();
});
function treeExport() {
  const definitions = [
    [
      "lbs",
      "sample-api",
      "com.example.api.controller",
      "UserController",
      "用户管理",
      "get-user",
      "GET",
      "/users",
      "查询用户",
    ],
    [
      "lbs",
      "sample-api",
      "com.example.api.controller",
      "UserController",
      "用户管理",
      "create-user",
      "POST",
      "/users",
      "创建用户",
    ],
    [
      "lbs",
      "sample-api",
      "com.example.api.controller",
      "TagController",
      "标签管理",
      "get-tags",
      "GET",
      "/tags",
      "标签列表",
    ],
    [
      "admin",
      "sample-server",
      "com.example.admin.controller",
      "UserController",
      "用户管理",
      "admin-user",
      "GET",
      "/admin/users",
      "管理员用户",
    ],
  ];
  return {
    document: doc,
    warnings: [],
    notices: [],
    endpoints: definitions.map(
      ([
        modulePath,
        module,
        packageName,
        controller,
        controllerName,
        id,
        method,
        path,
        summary,
      ]) => ({
        module_path: modulePath,
        module,
        package: packageName,
        controller,
        controller_name: controllerName,
        method,
        path,
        file: `${modulePath}/src/main/java/${packageName.replaceAll(".", "/")}/${controller}.java`,
        line: 1,
        handler: controller + ".handler",
        operation: { ...operation, operationId: id, summary },
      }),
    ),
  };
}
const groups = (p) => [...p.$("list").querySelectorAll(".api-tree-node")];
const findGroup = (p, label, ancestor) =>
  groups(p).find(
    (n) =>
      n.querySelector(":scope > summary .tree-label").textContent === label &&
      (!ancestor || n.dataset.nodeKey.includes(ancestor)),
  );
function context(p, element) {
  element.dispatchEvent(
    new p.window.MouseEvent("contextmenu", {
      bubbles: true,
      cancelable: true,
      clientX: 50,
      clientY: 60,
    }),
  );
}
function action(p, name) {
  p.$("context-menu").querySelector(`[data-action="${name}"]`).click();
}
test("按模块、压缩包名和 Controller 分组并显示准确数量", () => {
  const p = panel();
  p.reply({ op: "scan", export: treeExport() });
  assert.ok(findGroup(p, "sample-api"));
  assert.ok(findGroup(p, "sample-server"));
  assert.ok(findGroup(p, "com.example.api.controller"));
  assert.equal(
    findGroup(p, "sample-api").querySelector(":scope > summary .tree-count")
      .textContent,
    "(3)",
  );
  assert.equal(
    groups(p).filter(
      (n) =>
        n.querySelector(":scope > summary .tree-label").textContent ===
        "用户管理",
    ).length,
    2,
  );
  assert.equal(findGroup(p, "sample-api").open, false);
  assert.match(
    p.$("list").querySelector(".tree-columns").textContent,
    /名称路径/,
  );
  p.dom.window.close();
});
test("右键文件夹上传其全部接口，不包含同名的其他模块 Controller", () => {
  const p = panel();
  p.$("scan").click();
  p.reply({ op: "scan", export: treeExport() });
  const group = findGroup(p, "用户管理", "module:lbs");
  context(p, group.querySelector(":scope > summary"));
  assert.match(p.$("context-label").textContent, /用户管理（2 个接口）/);
  action(p, "upload");
  assert.deepEqual(p.sent.at(-1), {
    op: "upload",
    scope: "project",
    selected: ["get-user", "create-user"],
  });
  p.dom.window.close();
});
test("搜索不改变文件夹操作范围，接口菜单仅导出当前接口", () => {
  const p = panel();
  p.$("scan").click();
  p.reply({ op: "scan", export: treeExport() });
  p.$("search").value = "创建";
  p.$("search").dispatchEvent(new p.window.Event("input"));
  assert.equal(p.$("list").querySelectorAll("[data-endpoint]").length, 1);
  assert.ok(groups(p).every((n) => n.open));
  context(p, findGroup(p, "sample-api").querySelector(":scope > summary"));
  assert.match(p.$("context-label").textContent, /3 个接口/);
  action(p, "yaml");
  assert.deepEqual(p.sent.at(-1).selected, [
    "get-user",
    "create-user",
    "get-tags",
  ]);
  assert.equal(p.sent.at(-1).format, "yaml");
  p.reply({ op: "notice", message: "已导出" });
  context(p, p.$("list").querySelector("[data-endpoint]"));
  action(p, "json");
  assert.deepEqual(p.sent.at(-1), {
    op: "export",
    scope: "project",
    selected: ["create-user"],
    format: "json",
  });
  p.dom.window.close();
});
test("右键单个接口可复制完整路径", () => {
  const p = panel();
  p.reply({ op: "scan", export: treeExport() });
  context(p, p.$("list").querySelector('[data-endpoint="0"]'));
  assert.equal(
    p
      .$("context-menu")
      .querySelector('[data-action="copy-path"]')
      .classList.contains("hidden"),
    false,
  );
  action(p, "copy-path");
  assert.deepEqual(p.sent.at(-1), {
    op: "copy",
    text: "/users",
    label: "接口路径",
  });
  p.dom.window.close();
});
test("同步到 Apifox 先显示进行中，成功为成功样式，失败为错误样式", () => {
  const p = panel();
  p.reply({ op: "scan", export: treeExport() });
  context(p, p.$("list").querySelector('[data-endpoint="0"]'));
  action(p, "upload");
  assert.match(p.$("status").textContent, /正在同步 1 个接口到 Apifox/);
  assert.equal(p.$("status").classList.contains("error"), false);
  p.reply({ op: "notice", message: "同步完成：接口新增 1，更新 0" });
  assert.match(p.$("status").textContent, /同步完成：接口新增 1/);
  assert.equal(p.$("status").classList.contains("success"), true);
  assert.equal(p.$("status").classList.contains("error"), false);
  context(p, p.$("list").querySelector('[data-endpoint="0"]'));
  action(p, "upload");
  p.reply({ op: "error", message: "Apifox 返回 HTTP 401，请检查令牌权限" });
  assert.match(p.$("status").textContent, /HTTP 401/);
  assert.equal(p.$("status").classList.contains("error"), true);
  assert.equal(p.$("status").classList.contains("success"), false);
  p.dom.window.close();
});
test("树叶名称和路径均可预览接口，展开全部与空搜索结果可恢复", () => {
  const p = panel();
  p.reply({ op: "scan", export: treeExport() });
  p.$("expand-all").click();
  assert.ok(groups(p).every((n) => n.open));
  const row = p.$("list").querySelector('[data-endpoint="2"]');
  row.querySelector(".tree-path").click();
  assert.equal(JSON.parse(p.$("json").textContent).operationId, "get-tags");
  assert.equal(row.classList.contains("is-active"), true);
  p.$("search").value = "不存在的接口";
  p.$("search").dispatchEvent(new p.window.Event("input"));
  assert.match(p.$("list").textContent, /没有匹配的接口/);
  p.$("search").value = "";
  p.$("search").dispatchEvent(new p.window.Event("input"));
  assert.equal(p.$("list").querySelectorAll("[data-endpoint]").length, 4);
  p.dom.window.close();
});

test("删除所有勾选框、底部批量按钮及定位按钮，双击接口跳转源码", () => {
  const p = panel();
  p.reply({ op: "scan", export: treeExport() });
  assert.equal(
    p.window.document.querySelectorAll('input[type="checkbox"]').length,
    0,
  );
  assert.equal(p.$("upload"), null);
  assert.equal(p.$("export"), null);
  assert.equal(p.$("model").querySelector("button"), null);
  const title = p
    .$("list")
    .querySelector('[data-endpoint="2"] .endpoint-title');
  title.click();
  assert.equal(JSON.parse(p.$("json").textContent).operationId, "get-tags");
  assert.equal(p.sent.filter((v) => v.op === "navigate").length, 0);
  title.dispatchEvent(
    new p.window.MouseEvent("dblclick", { bubbles: true, cancelable: true }),
  );
  assert.deepEqual(p.sent.at(-1), { op: "navigate", operationId: "get-tags" });
  p.dom.window.close();
});
test("菜单键盘操作、Escape、点击外部和滚动均能关闭菜单", () => {
  const p = panel();
  p.reply({ op: "scan", export: treeExport() });
  const summary = findGroup(p, "sample-api").querySelector(":scope > summary");
  summary.dispatchEvent(
    new p.window.KeyboardEvent("keydown", {
      key: "F10",
      shiftKey: true,
      bubbles: true,
      cancelable: true,
    }),
  );
  const menu = p.$("context-menu");
  assert.equal(menu.classList.contains("hidden"), false);
  assert.equal(p.window.document.activeElement.dataset.action, "upload");
  menu.dispatchEvent(
    new p.window.KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }),
  );
  assert.equal(p.window.document.activeElement.dataset.action, "yaml");
  menu.dispatchEvent(
    new p.window.KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
  );
  assert.equal(menu.classList.contains("hidden"), true);
  assert.equal(p.window.document.activeElement, summary);
  context(p, summary);
  p.$("search").dispatchEvent(
    new p.window.Event("pointerdown", { bubbles: true }),
  );
  assert.equal(menu.classList.contains("hidden"), true);
  context(p, summary);
  p.$("list").dispatchEvent(new p.window.Event("scroll"));
  assert.equal(menu.classList.contains("hidden"), true);
  p.dom.window.close();
});
test("右键根节点可导出全部，重新扫描和忙碌状态不会执行旧菜单", () => {
  const p = panel();
  p.$("scan").click();
  p.reply({ op: "scan", export: treeExport() });
  context(p, findGroup(p, "接口数").querySelector(":scope > summary"));
  action(p, "json");
  assert.equal(p.sent.at(-1).selected.length, 4);
  const count = p.sent.length;
  context(p, findGroup(p, "接口数").querySelector(":scope > summary"));
  action(p, "upload");
  assert.equal(p.sent.length, count);
  p.reply({ op: "notice", message: "已导出" });
  context(p, findGroup(p, "接口数").querySelector(":scope > summary"));
  p.reply({ op: "scan", export: exp });
  assert.equal(p.$("context-menu").classList.contains("hidden"), true);
  action(p, "upload");
  assert.equal(p.sent.length, count);
  p.dom.window.close();
});
test("重新渲染时直接载入保存配置，不依赖初始化消息回复", () => {
  const state = {
    op: "config",
    config: {
      project_id: "12345",
      endpoint_folder: 76,
      title: "测试项目",
      base_url: "http://localhost:9000",
    },
    projectRoot: "/projects/sample-project",
    tokenSet: true,
  };
  const p = panel(state);
  assert.equal(p.$("project_id").value, "12345");
  assert.equal(p.$("endpoint_folder").value, "76");
  assert.equal(p.$("title").value, "测试项目");
  assert.equal(p.sent.length, 0);
  assert.match(p.$("config-project").textContent, /sample-project/);
  p.$("settings-toggle").click();
  assert.deepEqual(p.sent.at(-1), { op: "init" });
  p.reply(state);
  assert.equal(p.$("project_id").value, "12345");
  p.dom.window.close();
});
test("未保存的编辑不在重新打开面板时被覆盖，保存后以宿主确认值为准", () => {
  const state = {
    op: "config",
    config: {
      project_id: "12345",
      title: "旧配置",
      base_url: "http://localhost:9000",
      overwrite: "AUTO_MERGE",
    },
    projectRoot: "/project",
    tokenSet: false,
  };
  const p = panel(state);
  p.$("settings-toggle").click();
  p.reply(state);
  p.$("project_id").value = "67890";
  p.$("project_id").dispatchEvent(new p.window.Event("input"));
  p.$("settings-toggle").click();
  const count = p.sent.length;
  p.$("settings-toggle").click();
  assert.equal(p.sent.length, count);
  assert.equal(p.$("project_id").value, "67890");
  p.$("save-config").click();
  assert.equal(p.sent.at(-1).config.project_id, "67890");
  p.reply({ op: "error", message: "保存失败" });
  assert.equal(p.$("project_id").value, "67890");
  assert.match(p.$("status").textContent, /保存失败/);
  p.$("save-config").click();
  p.reply({
    ...state,
    saved: true,
    message: "配置已保存",
    config: { ...state.config, project_id: "67890" },
  });
  assert.match(p.$("status").textContent, /配置已保存/);
  p.$("settings-toggle").click();
  p.$("settings-toggle").click();
  assert.deepEqual(p.sent.at(-1), { op: "init" });
  p.dom.window.close();
});
test("迟到的配置刷新回复不会覆盖已经开始输入的新值", () => {
  const state = {
    op: "config",
    config: { project_id: "12345", title: "旧配置" },
    projectRoot: "/project",
    tokenSet: false,
  };
  const p = panel(state);
  p.$("settings-toggle").click();
  p.$("project_id").value = "67890";
  p.$("project_id").dispatchEvent(new p.window.Event("input"));
  p.reply(state);
  assert.equal(p.$("project_id").value, "67890");
  assert.equal(p.$("save-config").disabled, false);
  p.dom.window.close();
});
const remoteChoices = [
  { id: "11", name: "同名项目", team_id: "1", team_name: "团队 A" },
  { id: "22", name: "同名项目", team_id: "2", team_name: "团队 B" },
  { id: "33", name: "其他项目", team_id: "2", team_name: "团队 B" },
];
const pickerState = {
  op: "config",
  config: {
    project_id: "11",
    project_name: "同名项目",
    team_name: "团队 A",
    endpoint_folder: 7,
    schema_folder: 8,
    branch: 9,
    module: 10,
    title: "文档",
    base_url: "http://localhost:8080",
    overwrite: "AUTO_MERGE",
  },
  projectRoot: "/project",
  tokenSet: true,
};

const visiblePicker = (p) =>
  !p.$("project-picker").classList.contains("hidden");
const chooseOption = (p, id) =>
  p.$("project-choice").querySelector(`[data-project-id="${id}"]`).click();
const key = (p, target, value) =>
  p.$(target).dispatchEvent(
    new p.window.KeyboardEvent("keydown", {
      key: value,
      bubbles: true,
      cancelable: true,
    }),
  );
test("单一同步项目入口展示已选目标，首次点开自动加载并复用列表", () => {
  const p = panel(pickerState);
  assert.equal(p.$("project-name").textContent, "同名项目");
  assert.equal(p.$("project-meta").textContent, "团队 A · ID 11");
  assert.equal(p.$("project-manual").classList.contains("hidden"), true);
  assert.equal(p.window.document.querySelector("select#project-choice"), null);
  p.$("project-trigger").click();
  assert.deepEqual(p.sent.at(-1), { op: "list-projects" });
  assert.equal(visiblePicker(p), true);
  assert.equal(p.window.document.activeElement, p.$("project-filter"));
  p.reply({ op: "projects", projects: remoteChoices, notices: [] });
  assert.equal(p.$("project_id").value, "11");
  assert.equal(p.$("endpoint_folder").value, "7");
  assert.equal(
    p.$("project-choice").querySelectorAll('[role="option"]').length,
    3,
  );
  assert.equal(
    p
      .$("project-choice")
      .querySelector('[data-project-id="11"]')
      .getAttribute("aria-selected"),
    "true",
  );
  p.$("project-trigger").click();
  assert.equal(visiblePicker(p), false);
  const count = p.sent.length;
  p.$("project-trigger").click();
  assert.equal(p.sent.length, count);
  p.$("load-projects").click();
  assert.equal(p.sent.length, count + 1);
  p.dom.window.close();
});
test("选择后立即收起并聚焦入口，切换项目清理旧目录，保存名称不变", () => {
  const p = panel(pickerState);
  p.$("project-trigger").click();
  p.reply({ op: "projects", projects: remoteChoices, notices: [] });
  chooseOption(p, "22");
  assert.equal(visiblePicker(p), false);
  assert.equal(p.window.document.activeElement, p.$("project-trigger"));
  assert.equal(p.$("project_id").value, "22");
  for (const id of ["endpoint_folder", "schema_folder", "branch", "module"])
    assert.equal(p.$(id).value, "");
  assert.equal(p.$("project-name").textContent, "同名项目");
  assert.equal(p.$("project-meta").textContent, "团队 B · ID 22");
  assert.match(p.$("project-change-status").textContent, /保存后生效/);
  assert.equal(p.sent.filter((v) => v.op === "save-config").length, 0);
  p.$("save-config").click();
  assert.equal(p.sent.at(-1).config.project_name, "同名项目");
  assert.equal(p.sent.at(-1).config.team_name, "团队 B");
  assert.equal(p.sent.at(-1).config.endpoint_folder, null);
  p.dom.window.close();
});
test("搜索加方向键 Enter 可直接选择，Escape 取消且不改原项目", () => {
  const p = panel(pickerState);
  p.$("project-trigger").click();
  p.reply({ op: "projects", projects: remoteChoices, notices: [] });
  p.$("project-filter").value = "同名";
  p.$("project-filter").dispatchEvent(new p.window.Event("input"));
  assert.equal(
    p.$("project-choice").querySelectorAll('[role="option"]').length,
    2,
  );
  key(p, "project-filter", "ArrowDown");
  assert.equal(
    p.$("project-filter").getAttribute("aria-activedescendant"),
    "project-option-22",
  );
  key(p, "project-filter", "Enter");
  assert.equal(p.$("project_id").value, "22");
  assert.equal(visiblePicker(p), false);
  p.$("project-trigger").click();
  assert.equal(p.$("project-filter").value, "");
  p.$("project-filter").value = "33";
  p.$("project-filter").dispatchEvent(new p.window.Event("input"));
  key(p, "project-filter", "Escape");
  assert.equal(p.$("project_id").value, "22");
  assert.equal(visiblePicker(p), false);
  assert.equal(p.$("project-trigger").getAttribute("aria-expanded"), "false");
  p.dom.window.close();
});
test("选择同一项目保留目录，搜索与取消不会标记配置为已编辑", () => {
  const p = panel(pickerState);
  p.$("project-trigger").click();
  p.reply({ op: "projects", projects: remoteChoices, notices: [] });
  p.$("project-filter").value = "22";
  p.$("project-filter").dispatchEvent(new p.window.Event("input"));
  key(p, "project-filter", "Escape");
  p.$("settings-toggle").click();
  assert.equal(p.sent.at(-1).op, "init");
  p.reply(pickerState);
  p.$("project-trigger").click();
  chooseOption(p, "11");
  assert.equal(p.$("endpoint_folder").value, "7");
  assert.equal(p.$("project-change-status").classList.contains("hidden"), true);
  p.dom.window.close();
});
test("加载期间关闭后回复不再弹出，空列表不会反复自动加载", () => {
  const p = panel(pickerState);
  p.$("project-trigger").click();
  const count = p.sent.length;
  p.$("project-trigger").click();
  p.reply({ op: "projects", projects: [], notices: [] });
  assert.equal(visiblePicker(p), false);
  assert.equal(p.$("project_id").value, "11");
  p.$("project-trigger").click();
  assert.equal(p.sent.length, count);
  assert.match(p.$("project-list-status").textContent, /没有可用/);
  assert.equal(p.$("project-choice").children.length, 0);
  p.$("search").dispatchEvent(
    new p.window.Event("pointerdown", { bubbles: true }),
  );
  assert.equal(visiblePicker(p), false);
  p.dom.window.close();
});
test("错误可以刷新或手动输入，手动入口默认隐藏且不会覆盖原项目", () => {
  const p = panel(pickerState);
  p.$("project-trigger").click();
  p.reply({ op: "error", message: "令牌过期" });
  assert.equal(p.$("project_id").value, "11");
  assert.match(p.$("project-list-status").textContent, /令牌过期/);
  assert.equal(p.$("load-projects").disabled, false);
  p.$("project-manual-toggle").click();
  assert.equal(visiblePicker(p), false);
  assert.equal(p.$("project-manual").classList.contains("hidden"), false);
  p.$("project_id").value = "";
  p.$("project-manual-done").click();
  assert.equal(p.$("project-manual").classList.contains("hidden"), false);
  p.$("project_id").value = "555";
  p.$("project_id").dispatchEvent(new p.window.Event("input"));
  p.$("project-manual-done").click();
  assert.equal(p.$("project-manual").classList.contains("hidden"), true);
  assert.equal(p.$("project-name").textContent, "项目 555");
  p.$("save-config").click();
  assert.equal(p.sent.at(-1).config.project_id, "555");
  assert.equal(p.sent.at(-1).config.project_name, "");
  p.dom.window.close();
});
test("项目名称作为文本渲染，无结果搜索清楚提示且不修改配置", () => {
  const p = panel(pickerState);
  p.$("project-trigger").click();
  p.reply({
    op: "projects",
    projects: [
      {
        id: "22",
        name: "<img src=x onerror=alert(1)>",
        team_name: "团队",
        team_id: "2",
      },
    ],
    notices: [],
  });
  assert.equal(p.window.document.querySelectorAll("img").length, 0);
  p.$("project-filter").value = "不存在";
  p.$("project-filter").dispatchEvent(new p.window.Event("input"));
  assert.match(p.$("project-list-status").textContent, /没有匹配/);
  assert.equal(p.$("project_id").value, "11");
  assert.equal(
    p.$("project-filter").hasAttribute("aria-activedescendant"),
    false,
  );
  p.dom.window.close();
});
test("配置刷新尚未结束时点开选择器，会在刷新后自动加载项目", () => {
  const p = panel(pickerState);
  p.$("settings-toggle").click();
  assert.equal(p.sent.at(-1).op, "init");
  p.$("project-trigger").click();
  assert.equal(p.sent.at(-1).op, "init");
  p.reply(pickerState);
  assert.equal(p.sent.at(-1).op, "list-projects");
  assert.equal(visiblePicker(p), true);
  p.dom.window.close();
});
test("长包名使用整行分组且保留完整文字，树深度不会持续挤压名称宽度", () => {
  const p = panel();
  const e = treeExport();
  e.endpoints = e.endpoints.slice(0, 1);
  e.endpoints[0].package =
    "org.dromara.system.controller.verylongpackagename.withdeepbranches";
  e.endpoints[0].controller_name = "很长的控制器名称用于窄侧栏换行展示";
  e.endpoints[0].path =
    "/system/very-long-path/with/many/segments/and-a-long-name";
  e.endpoints[0].operation.summary =
    "这是一个很长的接口名称用于确认不会被省略截断";
  p.reply({ op: "scan", export: e });
  p.$("expand-all").click();
  const group = findGroup(p, e.endpoints[0].package);
  assert.ok(group);
  const summary = group.querySelector(":scope > summary");
  assert.equal(summary.children.length, 1);
  assert.equal(
    summary.querySelector(".tree-label").textContent,
    e.endpoints[0].package,
  );
  assert.equal(
    p.window.getComputedStyle(summary).gridTemplateColumns.replace(/\s/g, ""),
    "minmax(0,1fr)",
  );
  const row = p.$("list").querySelector("[data-endpoint]");
  assert.equal(row.querySelector(".route").textContent, e.endpoints[0].path);
  assert.equal(
    row.querySelector(".endpoint-title").textContent,
    e.endpoints[0].operation.summary,
  );
  assert.equal(
    p.window.getComputedStyle(row.querySelector(".endpoint-title")).whiteSpace,
    "normal",
  );
  assert.equal(
    p.window.getComputedStyle(row.querySelector(".route")).overflowWrap,
    "anywhere",
  );
  assert.equal(p.window.getComputedStyle(p.$("list")).overflowX, "hidden");
  for (const node of p.$("list").querySelectorAll(".api-tree-row"))
    assert.ok(Number(node.style.getPropertyValue("--tree-depth")) <= 5);
  p.dom.window.close();
});
test("窄树布局仍支持接口右键、预览和双击导航", () => {
  const p = panel();
  p.reply({ op: "scan", export: treeExport() });
  p.$("expand-all").click();
  const row = p.$("list").querySelector('[data-endpoint="1"]');
  row.querySelector(".endpoint-title").click();
  assert.equal(JSON.parse(p.$("json").textContent).operationId, "create-user");
  context(p, row);
  action(p, "json");
  assert.deepEqual(p.sent.at(-1).selected, ["create-user"]);
  p.reply({ op: "notice", message: "已导出" });
  row
    .querySelector(".tree-path")
    .dispatchEvent(
      new p.window.MouseEvent("dblclick", { bubbles: true, cancelable: true }),
    );
  assert.deepEqual(p.sent.at(-1), {
    op: "navigate",
    operationId: "create-user",
  });
  p.dom.window.close();
});

test("模型视图展示请求参数、请求体、字段约束和枚举字典说明且不含按钮", () => {
  const p = panel();
  p.reply({
    op: "scan",
    export: {
      document: {
        components: {
          schemas: {
            OrderStatus: {
              type: "integer",
              enum: [1, 2],
              "x-apifox-enum": [
                { value: 1, description: "待支付" },
                { value: 2, description: "已完成" },
              ],
            },
            CreateReq: {
              type: "object",
              required: ["title"],
              properties: {
                title: {
                  type: "string",
                  minLength: 2,
                  maxLength: 20,
                  description: "订单标题",
                },
                status: { $ref: "#/components/schemas/OrderStatus" },
              },
            },
          },
        },
      },
      warnings: [],
      notices: [],
      endpoints: [
        {
          method: "POST",
          path: "/orders/{id}",
          handler: "OrderController.create",
          file: "src/main/java/demo/OrderController.java",
          line: 12,
          operation: {
            operationId: "create-order",
            summary: "创建订单",
            parameters: [
              {
                name: "id",
                in: "path",
                required: true,
                description: "订单编号",
                schema: { type: "integer", minimum: 1 },
              },
            ],
            requestBody: {
              required: true,
              content: {
                "application/json": {
                  schema: { $ref: "#/components/schemas/CreateReq" },
                },
              },
            },
            responses: {
              200: {
                description: "OK",
                content: {
                  "application/json": {
                    schema: { $ref: "#/components/schemas/OrderStatus" },
                  },
                },
              },
            },
          },
        },
      ],
    },
  });
  const modelText = p.$("model").textContent;
  assert.ok(modelText.includes("请求参数"));
  assert.ok(modelText.includes("订单编号"));
  assert.ok(modelText.includes("range 1..+∞"));
  assert.ok(modelText.includes("请求体 *"));
  assert.ok(modelText.includes("len 2..20"));
  assert.ok(modelText.includes("1：待支付"));
  assert.ok(modelText.includes("2：已完成"));
  assert.ok(p.$("model").querySelector(".param-badge"));
  assert.ok(p.$("model").querySelector(".constraint"));
  assert.ok(p.$("model").querySelector(".enum-list"));
  assert.equal(p.$("model").querySelectorAll("button").length, 0);
  p.dom.window.close();
});

test("切换模块保留项目自动地址，手动覆盖仅作用于指定模块", () => {
  const p = panel();
  const exported = treeExport();
  exported.detected_url = "http://127.0.0.2:9091";
  p.reply({ op: "scan", export: exported });
  assert.ok(p.$("debug").contains(p.$("global_headers")));
  assert.equal(p.$("base_url").readOnly, true);
  assert.ok(p.$("url").value.startsWith("http://127.0.0.2:9091/"));
  p.$("url-mode").value = "manual";
  p.$("url-mode").dispatchEvent(new p.window.Event("change"));
  p.$("base_url").value = "https://demo.test:9443";
  p.$("save-debug").click();
  assert.equal(p.sent.at(-1).baseUrl, "https://demo.test:9443");
  p.reply({
    op: "debug-saved",
    module_urls: { lbs: "https://demo.test:9443" },
    global_headers: "",
  });
  assert.ok(p.$("url").value.startsWith("https://demo.test:9443/"));
  p.$("expand-all").click();
  p.$("list").querySelector('[data-endpoint="3"] .endpoint-title').click();
  assert.equal(p.$("base_url").value, exported.detected_url);
  assert.ok(p.$("url").value.startsWith(exported.detected_url + "/"));
  p.window.close();
});

test("按接口隔离调试草稿与响应、合并全局默认请求头并格式化响应 JSON 与耗时", () => {
  const p = panel({
    op: "config",
    projectRoot: "/project",
    config: {
      base_url: "http://localhost:9000",
      global_headers: '{"Authorization":"Bearer dev-token"}',
      global_headers_origin: "http://localhost:9000",
    },
    tokenSet: true,
  });
  const exported = treeExport();
  exported.endpoints[0].operation.parameters = [
    ...exported.endpoints[0].operation.parameters,
    { in: "header", name: "authorization", schema: { type: "string" } },
  ];
  p.reply({ op: "scan", export: exported });
  p.$("expand-all").click();

  // 第一个接口自动合并 global_headers
  const initialHeaders = JSON.parse(p.$("headers").value);
  assert.equal(initialHeaders.Authorization, "Bearer dev-token");
  assert.equal(Object.hasOwn(initialHeaders, "authorization"), false);
  const authInput = p
    .$("debug-params")
    .querySelector('[data-param-name="authorization"]');
  assert.equal(authInput.value, "Bearer dev-token");
  authInput.value = "updated";
  authInput.dispatchEvent(new p.dom.window.Event("input"));
  assert.deepEqual(JSON.parse(p.$("headers").value), {
    ...initialHeaders,
    Authorization: "updated",
  });

  // 修改第一个接口 URL 并收到响应
  p.$("url").value = "http://localhost:9000/users?custom=1";
  p.$("send").click();
  p.reply({
    op: "response",
    response: {
      status: 200,
      durationMs: 37,
      headers: [["content-type", "application/json"]],
      body: '{"code":0,"message":"成功"}',
    },
  });
  assert.ok(p.$("response").textContent.includes("HTTP 200 (37 ms)"));
  assert.ok(p.$("response").textContent.includes('"message": "成功"'));
  assert.ok(!p.$("response").textContent.includes('\\"message\\"'));

  // 切换到第二个接口：响应重置为默认提示，不残留上一接口响应
  p.$("list").querySelector('[data-endpoint="1"] .endpoint-title').click();
  assert.equal(p.$("response").textContent, "尚未发送请求");
  assert.equal(p.$("method").value, "POST");

  // 切回第一个接口：草稿与响应恢复
  p.$("list").querySelector('[data-endpoint="0"] .endpoint-title').click();
  assert.equal(p.$("url").value, "http://localhost:9000/users?custom=1");
  assert.ok(p.$("response").textContent.includes("HTTP 200 (37 ms)"));

  // 点击重置示例恢复默认 URL 与未发送状态
  p.$("reset-debug").click();
  assert.equal(p.$("url").value, "http://localhost:9000/users?id=1");
  assert.equal(p.$("response").textContent, "尚未发送请求");
  p.dom.window.close();
});

test("快捷参数填充联动更新 URL 与请求头，未替换路径参数时阻止发送", () => {
  const p = panel();
  p.reply({
    op: "scan",
    export: {
      document: { components: { schemas: {} } },
      warnings: [],
      notices: [],
      endpoints: [
        {
          method: "GET",
          path: "/users/{id}",
          handler: "UserController.detail",
          file: "src/main/java/demo/UserController.java",
          line: 10,
          operation: {
            operationId: "user-detail",
            summary: "用户详情",
            parameters: [
              {
                name: "id",
                in: "path",
                required: true,
                schema: { type: "string" },
              },
              {
                name: "keyword",
                in: "query",
                required: false,
                schema: { type: "string" },
              },
              {
                name: "X-Trace",
                in: "header",
                required: false,
                schema: { type: "string" },
              },
            ],
            responses: { 200: { description: "OK" } },
          },
        },
      ],
    },
  });

  // 未替换 {id} 时点击发送会被拦截
  const beforeCount = p.sent.length;
  p.$("send").click();
  assert.equal(p.sent.length, beforeCount);
  assert.ok(p.$("status").textContent.includes("{id}"));

  // 通过快捷参数输入框填写 path / query / header
  const pathInput = p
    .$("debug-params")
    .querySelector('input[data-param-name="id"][data-param-in="path"]');
  const queryInput = p
    .$("debug-params")
    .querySelector('input[data-param-name="keyword"][data-param-in="query"]');
  const headerInput = p
    .$("debug-params")
    .querySelector('input[data-param-name="X-Trace"][data-param-in="header"]');
  pathInput.value = "42";
  pathInput.dispatchEvent(new p.window.Event("input", { bubbles: true }));
  queryInput.value = "alice";
  queryInput.dispatchEvent(new p.window.Event("input", { bubbles: true }));
  headerInput.value = "trace-99";
  headerInput.dispatchEvent(new p.window.Event("input", { bubbles: true }));

  assert.equal(
    p.$("url").value,
    "http://localhost:8080/users/42?keyword=alice",
  );
  assert.equal(JSON.parse(p.$("headers").value)["X-Trace"], "trace-99");

  p.$("send").click();
  assert.equal(p.sent.at(-1).op, "debug");
  assert.equal(
    p.sent.at(-1).url,
    "http://localhost:8080/users/42?keyword=alice",
  );
  p.dom.window.close();
});

test("搜索筛选下文件夹右键提供仅筛选结果操作，单接口右键支持复制 cURL 与定位源码", () => {
  const p = panel();
  p.reply({ op: "scan", export: treeExport() });
  p.$("search").value = "创建";
  p.$("search").dispatchEvent(new p.window.Event("input", { bubbles: true }));

  const group = findGroup(p, "用户管理");
  const summary = group.querySelector(":scope > summary");
  context(p, summary);
  const uploadVisible = p
    .$("context-menu")
    .querySelector('[data-action="upload-visible"]');
  assert.ok(!uploadVisible.classList.contains("hidden"));
  action(p, "upload-visible");
  assert.equal(p.sent.at(-1).op, "upload");
  assert.deepEqual(p.sent.at(-1).selected, ["create-user"]);
  p.reply({ op: "notice", message: "已同步" });

  // 原 upload 仍针对文件夹内全部接口
  context(p, summary);
  action(p, "upload");
  assert.deepEqual(p.sent.at(-1).selected, ["get-user", "create-user"]);
  p.reply({ op: "notice", message: "已同步全部" });

  const row = p.$("list").querySelector("[data-endpoint]");
  context(p, row);
  assert.ok(
    !p
      .$("context-menu")
      .querySelector('[data-action="copy-curl"]')
      .classList.contains("hidden"),
  );
  assert.ok(
    !p
      .$("context-menu")
      .querySelector('[data-action="navigate"]')
      .classList.contains("hidden"),
  );
  action(p, "copy-curl");
  assert.equal(p.sent.at(-1).op, "copy");
  assert.ok(p.sent.at(-1).text.includes("curl -X POST"));
  p.reply({ op: "notice", message: "已复制" });

  context(p, row);
  action(p, "navigate");
  assert.deepEqual(p.sent.at(-1), {
    op: "navigate",
    operationId: "create-user",
  });
  p.dom.window.close();
});

test("OpenAPI 标签页工具栏支持单接口同步、复制、定位并展示关联模型", () => {
  const p = panel();
  p.reply({ op: "scan", export: treeExport() });
  assert.equal(JSON.parse(p.$("json").textContent).operationId, "get-user");
  assert.ok(p.$("spec-schemas").textContent.includes("User"));

  p.$("copy-spec").click();
  assert.equal(p.sent.at(-1).op, "copy");
  assert.ok(p.sent.at(-1).text.includes('"operationId": "get-user"'));
  p.reply({ op: "notice", message: "已复制" });

  p.$("sync-current").click();
  assert.equal(p.sent.at(-1).op, "upload");
  assert.deepEqual(p.sent.at(-1).selected, ["get-user"]);
  p.reply({ op: "notice", message: "已上传" });

  p.$("locate-current").click();
  assert.deepEqual(p.sent.at(-1), {
    op: "navigate",
    operationId: "get-user",
  });
  p.dom.window.close();
});

test("错误诊断自动展开且支持点击文件名跳转，带警告接口在树中标记", () => {
  const p = panel();
  const e = treeExport();
  e.warnings = [
    "未找到类型 BrokenDto（src/main/java/demo/UserController.java）",
  ];
  e.endpoints[0].warnings = [
    "未找到类型 BrokenDto（src/main/java/demo/UserController.java）",
  ];
  p.reply({ op: "scan", export: e });
  assert.equal(p.$("diagnostics").open, true);

  p.$("expand-all").click();
  const firstRow = p.$("list").querySelector('[data-endpoint="0"]');
  assert.ok(firstRow.classList.contains("has-warning"));

  const link = p.$("diagnostic-list").querySelector(".diagnostic-link");
  assert.ok(link);
  assert.equal(link.textContent, "src/main/java/demo/UserController.java");
  link.click();
  assert.deepEqual(p.sent.at(-1), {
    op: "navigate",
    file: "src/main/java/demo/UserController.java",
  });
  p.dom.window.close();
});

test("宿主 focus-endpoint 推送与初始 focusOperationId 自动选中目标接口并切换标签页", () => {
  const p = panel({
    op: "config",
    projectRoot: "/project",
    config: {},
    tokenSet: false,
    focusOperationId: "create-user",
    focusTab: "debug",
  });
  p.reply({ op: "scan", export: treeExport() });
  assert.equal(JSON.parse(p.$("json").textContent).operationId, "create-user");
  assert.equal(p.$("debug").classList.contains("hidden"), false);

  // 运行时收到不带 clientId 的 focus-endpoint 推送
  p.receive({
    op: "focus-endpoint",
    projectRoot: "/project",
    operationId: "get-user",
    tab: "spec",
  });
  assert.equal(JSON.parse(p.$("json").textContent).operationId, "get-user");
  assert.equal(p.$("spec").classList.contains("hidden"), false);
  p.dom.window.close();
});

test("未解析外部类型显示确认后可同步，真实错误仍提示需修复后同步", () => {
  const p = panel();
  const e = treeExport();
  e.warnings = [
    "无法解析类型 FlowDefinition（src/main/java/demo/UserController.java），未推测字段",
  ];
  p.reply({ op: "scan", export: e });
  assert.match(
    p.$("diagnostic-summary").textContent,
    /1 条未解析类型（确认后可同步）/,
  );
  assert.doesNotMatch(p.$("diagnostic-summary").textContent, /需修复后同步/);

  e.warnings.push("重复路由 GET /users（原始路由 /users），保留首个声明");
  p.reply({ op: "scan", export: e });
  assert.match(
    p.$("diagnostic-summary").textContent,
    /1 条错误（需修复后同步），1 条未解析类型（确认后可同步）/,
  );
  p.dom.window.close();
});

test("超大扫描分片消息重组后完整渲染，且切换项目时清理未完成分片", () => {
  const p = panel();
  p.$("scan").click();
  const req = p.rawSent.at(-1);
  assert.equal(p.$("scan").disabled, true);

  const full = JSON.stringify({
    op: "scan",
    clientId: req.clientId,
    requestId: req.requestId,
    projectRoot: "/project",
    scannedAtMs: 1700000000000,
    snapshotSaved: true,
    export: treeExport(),
  });
  const mid = Math.floor(full.length / 2);

  // 乱序到达且包含不匹配 requestId 的干扰分片
  p.receive({
    op: "chunk",
    clientId: req.clientId,
    requestId: req.requestId + 99,
    projectRoot: "/project",
    index: 0,
    total: 1,
    data: "{}",
  });
  p.receive({
    op: "chunk",
    clientId: req.clientId,
    requestId: req.requestId,
    projectRoot: "/project",
    index: 1,
    total: 2,
    data: full.slice(mid),
  });
  assert.equal(p.$("scan").disabled, true);
  assert.equal(p.$("count").textContent, "0 个接口");

  p.receive({
    op: "chunk",
    clientId: req.clientId,
    requestId: req.requestId,
    projectRoot: "/project",
    index: 0,
    total: 2,
    data: full.slice(0, mid),
  });
  assert.equal(p.$("scan").disabled, false);
  assert.equal(p.$("count").textContent, "4 个接口");

  // 收到一半切项目后，旧分片不会串入新项目
  p.$("scan").click();
  const req2 = p.rawSent.at(-1);
  p.receive({
    op: "chunk",
    clientId: req2.clientId,
    requestId: req2.requestId,
    projectRoot: "/project",
    index: 0,
    total: 2,
    data: full.slice(0, mid),
  });
  p.receive({
    op: "config",
    clientId: req2.clientId,
    requestId: req2.requestId,
    projectRoot: "/other",
    config: {},
    tokenSet: false,
  });
  assert.equal(p.$("count").textContent, "0 个接口");
  p.dom.window.close();
});

test("侧栏直接保存与清除访问令牌，不污染配置脏状态与项目隔离", () => {
  const p = panel();
  p.$("settings-toggle").click();
  p.reply({
    op: "config",
    projectRoot: "/project",
    config: { title: "初始标题" },
    tokenSet: false,
    privateTokenSet: false,
  });

  assert.equal(p.$("clear-token").classList.contains("hidden"), true);
  assert.match(p.$("token").textContent, /Settings → Plugins/);

  // 未输入令牌直接点击保存应给出提示而不发送请求
  const beforeCount = p.sent.length;
  p.$("save-token").click();
  assert.equal(p.sent.length, beforeCount);
  assert.match(p.$("status").textContent, /请先输入访问令牌/);

  // 先编辑未保存的表单字段，再保存令牌，不应丢失未保存输入或污染 configDirty
  p.$("title").value = "未保存标题";
  p.$("title").dispatchEvent(new p.window.Event("input"));
  p.$("token-input").value = "  my-secret-token  ";
  p.$("save-token").click();
  assert.deepEqual(p.sent.at(-1), {
    op: "save-token",
    target: "public",
    value: "my-secret-token",
  });
  p.reply({
    op: "token-updated",
    tokenSet: true,
    privateTokenSet: false,
    message: "Apifox Access Token 已保存到系统密钥库",
  });
  assert.equal(p.$("token-input").value, "");
  assert.equal(p.$("clear-token").classList.contains("hidden"), false);
  assert.equal(p.$("title").value, "未保存标题");
  assert.match(p.$("token").textContent, /已保存在系统密钥库/);

  // 填写私有化地址后自动切换为 private 令牌目标
  p.$("private_api_url").value = "https://apifox.internal";
  p.$("private_api_url").dispatchEvent(new p.window.Event("input"));
  assert.equal(p.$("token-label").textContent, "私有化令牌");
  assert.equal(p.$("clear-token").classList.contains("hidden"), true);
  p.$("token-input").value = "priv-token";
  p.$("save-token").click();
  assert.deepEqual(p.sent.at(-1), {
    op: "save-token",
    target: "private",
    value: "priv-token",
    private_api_url: "https://apifox.internal",
  });
  p.reply({
    op: "token-updated",
    tokenSet: true,
    privateTokenSet: true,
    privateTokenServer: "https://apifox.internal",
    message: "Apifox Private Access Token 已保存到系统密钥库",
  });
  assert.equal(p.$("clear-token").classList.contains("hidden"), false);

  // 清除私有化令牌
  p.$("clear-token").click();
  assert.deepEqual(p.sent.at(-1), {
    op: "delete-token",
    target: "private",
    private_api_url: "https://apifox.internal",
  });
  p.reply({
    op: "token-updated",
    tokenSet: true,
    privateTokenSet: false,
    privateTokenServer: "",
    message: "Apifox Private Access Token 已从系统密钥库清除",
  });
  assert.equal(p.$("clear-token").classList.contains("hidden"), true);
  p.dom.window.close();
});

test("宿主原生确认不可用时展示侧栏确认卡片，确认、取消、XSS 转义和切换项目均安全", () => {
  const p = panel(localState("/A", "8001"));
  scanLocal(p, "A接口");
  context(p, p.$("list").querySelector("[data-endpoint]"));
  action(p, "upload");
  p.reply({
    op: "confirm-action",
    confirmId: "confirm-1",
    action: "upload",
    title: "同步到 Apifox<img src=x onerror=1>",
    body: "确认正文<script>alert(1)</script>",
    okLabel: "确认同步",
  });
  assert.equal(p.$("confirm-box").classList.contains("hidden"), false);
  assert.equal(p.$("confirm-box").querySelector("img"), null);
  assert.equal(p.$("confirm-box").querySelector("script"), null);
  assert.equal(
    p.$("confirm-title").textContent,
    "同步到 Apifox<img src=x onerror=1>",
  );
  assert.equal(
    p.$("confirm-body").textContent,
    "确认正文<script>alert(1)</script>",
  );

  p.$("confirm-ok").click();
  assert.equal(p.$("confirm-box").classList.contains("hidden"), true);
  assert.deepEqual(p.sent.at(-1), {
    op: "confirm-action",
    confirmId: "confirm-1",
    accepted: true,
  });
  p.reply({
    op: "notice",
    message: "同步完成：接口新增 1，更新 0，忽略 0；模型新增 0，更新 0",
  });
  assert.equal(p.$("status").classList.contains("success"), true);

  context(p, p.$("list").querySelector("[data-endpoint]"));
  action(p, "upload");
  p.reply({
    op: "confirm-action",
    confirmId: "confirm-2",
    action: "upload",
    title: "同步到 Apifox",
    body: "再次确认",
    okLabel: "确认同步",
  });
  p.$("confirm-cancel").click();
  assert.equal(p.$("confirm-box").classList.contains("hidden"), true);
  assert.deepEqual(p.sent.at(-1), {
    op: "confirm-action",
    confirmId: "confirm-2",
    accepted: false,
  });
  p.reply({ op: "notice", message: "已取消同步" });
  assert.equal(p.$("status").classList.contains("success"), false);

  context(p, p.$("list").querySelector("[data-endpoint]"));
  action(p, "upload");
  p.reply({
    op: "confirm-action",
    confirmId: "confirm-3",
    action: "upload",
    title: "同步到 Apifox",
    body: "切项目测试",
    okLabel: "确认同步",
  });
  assert.equal(p.$("confirm-box").classList.contains("hidden"), false);
  changeLocalProject(p, localState("/B", "8002"));
  assert.equal(p.$("confirm-box").classList.contains("hidden"), true);
  p.window.close();
});

function moduleExport() {
  const value = JSON.parse(JSON.stringify(exp));
  value.endpoints[0].module = "svc-a";
  value.endpoints[0].module_path = "svc-a";
  const second = JSON.parse(JSON.stringify(value.endpoints[0]));
  second.path = "/orders";
  second.module = "svc-b";
  second.module_path = "svc-b";
  second.operation.operationId = "stable-orders-get";
  value.endpoints.push(second);
  value.rule_prefixes = { "svc-a": "/shop" };
  return value;
}

test("父目录只提供继承前缀，隐藏映射在保存时保留", () => {
  const state = localState("/project", "42");
  state.config.module_settings = { video: { apifox_module: "33", prefix: "" } };
  const p = panel(state);
  const value = moduleExport();
  value.endpoints = [value.endpoints[0]];
  value.endpoints[0].module_path = "video/video-web";
  value.endpoints[0].module = "video-web";
  value.rule_prefixes = { video: "/gateway" };
  p.reply({ op: "scan", export: value });
  const rows = p.$("module-rows").querySelectorAll(".module-row");
  assert.equal(rows.length, 1);
  assert.equal(rows[0].dataset.modulePath, "video/video-web");
  assert.match(rows[0].querySelector(".module-prefix").placeholder, /gateway/);
  p.$("save-config").click();
  assert.deepEqual(
    p.sent.at(-1).config.module_settings,
    state.config.module_settings,
  );
  p.window.close();
});

test("扫描后按本地模块渲染映射行，统一由保存项目配置保存且保留 64 位字符串 ID", () => {
  const p = panel(localState("/project", "42"));
  p.reply({ op: "scan", export: moduleExport() });
  const rows = () => p.$("module-rows").querySelectorAll(".module-row");
  assert.equal(rows().length, 2);
  assert.equal(rows()[0].dataset.modulePath, "svc-a");
  assert.match(
    rows()[0].querySelector(".module-prefix").placeholder,
    /留空沿用配置：\/shop/,
  );
  p.$("load-modules").click();
  assert.deepEqual(p.sent.at(-1), {
    op: "list-modules",
    private_api_url: "",
    project_id: "42",
  });
  p.reply({
    op: "modules",
    modules: [
      { id: "11", name: "用户", is_default: true },
      { id: "22", name: "订单", is_default: false },
    ],
  });
  const selectA = rows()[0].querySelector(".module-target");
  assert.ok(
    [...selectA.options].some(
      (o) => o.value === "11" && o.textContent.includes("用户（默认"),
    ),
  );
  selectA.value = "11";
  selectA.dispatchEvent(new p.window.Event("change"));
  const prefixA = rows()[0].querySelector(".module-prefix");
  prefixA.value = "/gw-a";
  prefixA.dispatchEvent(new p.window.Event("input"));

  const selectB = rows()[1].querySelector(".module-target");
  selectB.value = "manual";
  selectB.dispatchEvent(new p.window.Event("change"));
  const manualB = rows()[1].querySelector(".module-manual-id");
  assert.equal(manualB.classList.contains("hidden"), false);
  manualB.value = "9007199254740993";
  manualB.dispatchEvent(new p.window.Event("input"));

  p.$("save-config").click();
  const savedReq = p.sent.at(-1);
  assert.equal(savedReq.op, "save-config");
  assert.deepEqual(savedReq.config.module_settings, {
    "svc-a": { apifox_module: "11", prefix: "/gw-a" },
    "svc-b": { apifox_module: "9007199254740993", prefix: "" },
  });
  p.reply({
    op: "config",
    saved: true,
    config: {
      ...localState("/project", "42").config,
      module_settings: savedReq.config.module_settings,
    },
  });
  assert.equal(rows()[0].querySelector(".module-target").value, "11");
  assert.equal(rows()[0].querySelector(".module-prefix").value, "/gw-a");
  assert.equal(
    rows()[1].querySelector(".module-target").value,
    "9007199254740993",
  );
  p.window.close();
});

test("拉取模块列表成功或失败均保留未保存映射草稿，手动 ID 非数字阻止保存", () => {
  const p = panel(localState("/project", "42"));
  p.reply({ op: "scan", export: moduleExport() });
  const row0 = () => p.$("module-rows").querySelectorAll(".module-row")[0];
  row0().querySelector(".module-prefix").value = "/draft-prefix";
  row0()
    .querySelector(".module-prefix")
    .dispatchEvent(new p.window.Event("input"));
  row0().querySelector(".module-target").value = "manual";
  row0()
    .querySelector(".module-target")
    .dispatchEvent(new p.window.Event("change"));
  row0().querySelector(".module-manual-id").value = "abc";
  row0()
    .querySelector(".module-manual-id")
    .dispatchEvent(new p.window.Event("input"));

  p.$("load-modules").click();
  p.reply({ op: "error", message: "未设置访问令牌（apifox_token）" });
  assert.match(p.$("module-mapping-status").textContent, /未设置访问令牌/);
  assert.equal(row0().querySelector(".module-prefix").value, "/draft-prefix");
  assert.equal(row0().querySelector(".module-target").value, "manual");
  assert.equal(row0().querySelector(".module-manual-id").value, "abc");

  p.$("load-modules").click();
  p.reply({ op: "modules", modules: [] });
  assert.match(p.$("module-mapping-status").textContent, /暂无可选模块/);
  assert.equal(row0().querySelector(".module-prefix").value, "/draft-prefix");
  assert.equal(row0().querySelector(".module-manual-id").value, "abc");

  const sentCount = p.sent.length;
  p.$("save-config").click();
  assert.equal(p.sent.length, sentCount);
  assert.match(p.$("status").textContent, /必须是数字/);
  p.window.close();
});

test("切换远端项目/服务器/令牌即时清理远端模块选项与选择，并保留本地前缀", () => {
  const state = localState("/A", "42");
  state.config.module_settings = {
    "svc-a": { apifox_module: "11", prefix: "/gw-a" },
    "svc-b": { apifox_module: "22", prefix: "" },
  };
  const p = panel(state);
  p.reply({ op: "scan", export: moduleExport() });
  p.$("load-modules").click();
  p.reply({
    op: "modules",
    modules: [{ id: "11", name: "用户", is_default: true }],
  });

  // 切换远端项目后，旧模块下拉和已选模块 ID 清空（即使前缀为空也不回退复活），本地前缀保留
  p.$("project_id").value = "99";
  p.$("project_id").dispatchEvent(new p.window.Event("input"));
  const rowA = () => p.$("module-rows").querySelectorAll(".module-row")[0];
  const rowB = () => p.$("module-rows").querySelectorAll(".module-row")[1];
  assert.equal(rowA().querySelector(".module-target").value, "");
  assert.equal(rowA().querySelector(".module-prefix").value, "/gw-a");
  assert.equal(rowB().querySelector(".module-target").value, "");
  assert.deepEqual(
    [...rowA().querySelector(".module-target").options].map((o) => o.value),
    ["", "manual"],
  );

  // 切换本地项目再切回时保留未保存草稿
  changeLocalProject(p, localState("/B", "8002"));
  assert.match(p.$("module-rows").textContent, /扫描接口后列出本地模块/);
  changeLocalProject(p, state);
  assert.equal(rowA().querySelector(".module-prefix").value, "/gw-a");
  assert.equal(rowB().querySelector(".module-target").value, "");

  // 令牌变更也清空旧远端模块列表
  p.$("load-modules").click();
  p.reply({
    op: "modules",
    modules: [{ id: "22", name: "订单", is_default: false }],
  });
  p.$("token-input").value = "APS-new";
  p.$("save-token").click();
  p.reply({
    op: "token-updated",
    tokenSet: true,
    privateTokenSet: false,
    message: "已保存",
  });
  assert.deepEqual(
    [...rowA().querySelector(".module-target").options].map((o) => o.value),
    ["", "manual"],
  );
  p.window.close();
});

test("手动将已保存的模块映射清空为默认后，刷新模块列表不会恢复旧值", () => {
  const state = localState("/project", "42");
  state.config.module_settings = {
    "svc-a": { apifox_module: "11", prefix: "" },
  };
  const p = panel(state);
  p.reply({ op: "scan", export: moduleExport() });
  const rowA = () => p.$("module-rows").querySelectorAll(".module-row")[0];
  const selectA = rowA().querySelector(".module-target");
  assert.equal(selectA.value, "11");
  selectA.value = "";
  selectA.dispatchEvent(new p.window.Event("change"));
  p.$("load-modules").click();
  p.reply({
    op: "modules",
    modules: [{ id: "11", name: "用户", is_default: true }],
  });
  assert.equal(rowA().querySelector(".module-target").value, "");
  p.window.close();
});

test("请求期间切换项目或服务器时丢弃旧目标的延迟模块查询响应与报错", () => {
  const p = panel(localState("/project", "42"));
  p.reply({ op: "scan", export: moduleExport() });

  // 在项目 42 发起查询，尚未返回时切到项目 43
  p.$("load-modules").click();
  p.$("project_id").value = "43";
  p.$("project_id").dispatchEvent(new p.window.Event("input"));
  p.reply({
    op: "modules",
    private_api_url: "",
    project_id: "42",
    modules: [{ id: "11", name: "用户", is_default: true }],
  });

  const rowA = () => p.$("module-rows").querySelectorAll(".module-row")[0];
  assert.deepEqual(
    [...rowA().querySelector(".module-target").options].map((o) => o.value),
    ["", "manual"],
  );
  assert.equal(rowA().querySelector(".module-target").value, "");
  p.$("save-config").click();
  const saved = p.sent.at(-1);
  assert.equal(saved.op, "save-config");
  assert.equal(saved.config.project_id, "43");
  assert.deepEqual(saved.config.module_settings, {});
  p.reply({
    op: "config",
    saved: true,
    config: { ...localState("/project", "43").config, module_settings: {} },
  });

  // 未携带 project_id 的旧响应也通过 pendingModulesKey 丢弃；延迟报错同样丢弃
  p.$("load-modules").click();
  p.$("project_id").value = "44";
  p.$("project_id").dispatchEvent(new p.window.Event("input"));
  p.reply({
    op: "modules",
    modules: [{ id: "99", name: "旧模块", is_default: false }],
  });
  assert.deepEqual(
    [...rowA().querySelector(".module-target").options].map((o) => o.value),
    ["", "manual"],
  );

  p.$("load-modules").click();
  p.$("private_api_url").value = "https://private.example";
  p.$("private_api_url").dispatchEvent(new p.window.Event("input"));
  p.reply({ op: "error", message: "旧项目报错" });
  assert.equal(p.$("module-mapping-status").textContent, "");
  assert.doesNotMatch(p.$("status").textContent, /旧项目报错/);
  p.window.close();
});

test("诊断跳转保留路径内的中英文括号和嵌套目录", () => {
  const p = panel();
  const e = treeExport();
  const files = ["tools（旧（1））/src/Bad.java", "api(v2)/src/旧(备份)/C.kt"];
  e.warnings = [
    `源码语法未完成：第 1 行 { 未闭合（${files[0]}），请完成源码编辑后重新扫描`,
    `未找到类型 BrokenDto(${files[1]})`,
  ];
  p.reply({ op: "scan", export: e });
  const links = [
    ...p.$("diagnostic-list").querySelectorAll(".diagnostic-link"),
  ];
  assert.deepEqual(
    links.map((link) => link.textContent),
    files,
  );
  links[0].click();
  assert.deepEqual(p.sent.at(-1), { op: "navigate", file: files[0] });
  p.dom.window.close();
});

test("侧栏展示已废弃接口和参数标记且不重复", () => {
  const p = panel();
  p.reply({
    op: "scan",
    export: {
      document: { components: { schemas: {} } },
      warnings: [],
      notices: [],
      endpoints: [
        {
          method: "GET",
          path: "/old",
          handler: "DemoController.old",
          file: "src/main/java/demo/DemoController.java",
          line: 10,
          operation: {
            operationId: "old-op",
            summary: "旧接口",
            deprecated: true,
            parameters: [
              {
                name: "onlyParam",
                in: "query",
                required: false,
                schema: { type: "string" },
                deprecated: true,
              },
              {
                name: "bothDep",
                in: "query",
                required: false,
                schema: { type: "string", deprecated: true },
                deprecated: true,
              },
            ],
            responses: { 200: { description: "成功" } },
          },
        },
        {
          method: "GET",
          path: "/active",
          handler: "DemoController.active",
          file: "src/main/java/demo/DemoController.java",
          line: 20,
          operation: {
            operationId: "active-op",
            summary: "正常接口",
            parameters: [],
            responses: { 200: { description: "成功" } },
          },
        },
      ],
    },
  });
  const oldRow = p.$("list").querySelector('[data-endpoint="0"]');
  const activeRow = p.$("list").querySelector('[data-endpoint="1"]');
  assert.equal(oldRow.classList.contains("is-deprecated"), true);
  assert.match(oldRow.querySelector(".endpoint-title").title, /已废弃/);
  assert.equal(activeRow.classList.contains("is-deprecated"), false);

  oldRow.querySelector(".endpoint-title").click();
  assert.ok(
    p.$("model").textContent.includes("该接口已标记为废弃（deprecated）"),
  );
  const constraints = [
    ...p.$("model").querySelectorAll("summary .constraint"),
  ].map((el) => el.textContent);
  assert.deepEqual(constraints, ["deprecated", "deprecated"]);

  activeRow.querySelector(".endpoint-title").click();
  assert.ok(
    !p.$("model").textContent.includes("该接口已标记为废弃（deprecated）"),
  );
  p.dom.window.close();
});

test("界面显示开关独立持久化、不污染项目配置并保留错误警告标记", () => {
  const p = panel();
  const scanExport = {
    ...exp,
    warnings: ["无法解析类型 MissingDto（src/Api.java）"],
    endpoints: [
      {
        ...exp.endpoints[0],
        warnings: ["无法解析类型 MissingDto（src/Api.java）"],
      },
    ],
  };
  p.reply({ op: "scan", export: scanExport });

  // 默认全部显示
  assert.equal(p.$("pref-show-detail").getAttribute("aria-checked"), "true");
  assert.equal(
    p.$("pref-show-error-banner").getAttribute("aria-checked"),
    "true",
  );
  assert.equal(p.$("detail-panel").classList.contains("hidden"), false);
  assert.equal(
    p.window.document.body.classList.contains("detail-hidden"),
    false,
  );
  assert.equal(p.$("diagnostics").classList.contains("hidden"), false);

  // 关闭底部详情面板：隐藏 #detail-panel，释放树高度，发送 save-ui-prefs 且不置 configDirty
  p.$("pref-show-detail").click();
  assert.equal(p.$("pref-show-detail").getAttribute("aria-checked"), "false");
  assert.equal(p.$("detail-panel").classList.contains("hidden"), true);
  assert.equal(
    p.window.document.body.classList.contains("detail-hidden"),
    true,
  );
  assert.deepEqual(p.sent.at(-1), {
    op: "save-ui-prefs",
    uiPrefs: { showDetailPanel: false, showErrorBanner: true },
  });
  p.reply({
    op: "ui-prefs",
    uiPrefs: { showDetailPanel: false, showErrorBanner: true },
  });

  // 未污染 configDirty：远端配置刷新仍可正常回填
  p.$("settings-toggle").click();
  p.reply({
    op: "config",
    config: { project_id: "456", title: "刷新标题" },
    uiPrefs: { showDetailPanel: false, showErrorBanner: true },
    tokenSet: false,
  });
  assert.equal(p.$("project_id").value, "456");

  // 重新扫描后关闭顶部错误栏：保留树上警告图标，重新开启无需重扫即可显示
  p.reply({ op: "scan", export: scanExport });
  assert.equal(p.$("diagnostics").classList.contains("hidden"), false);
  p.$("pref-show-error-banner").click();
  assert.equal(
    p.$("pref-show-error-banner").getAttribute("aria-checked"),
    "false",
  );
  assert.equal(p.$("diagnostics").classList.contains("hidden"), true);
  assert.ok(
    p
      .$("list")
      .querySelector('[data-endpoint="0"]')
      .classList.contains("has-warning"),
  );
  assert.deepEqual(p.sent.at(-1), {
    op: "save-ui-prefs",
    uiPrefs: { showDetailPanel: false, showErrorBanner: false },
  });
  p.reply({
    op: "ui-prefs",
    uiPrefs: { showDetailPanel: false, showErrorBanner: false },
  });

  p.$("pref-show-error-banner").click();
  assert.equal(
    p.$("pref-show-error-banner").getAttribute("aria-checked"),
    "true",
  );
  assert.equal(p.$("diagnostics").classList.contains("hidden"), false);
  assert.match(p.$("diagnostic-summary").textContent, /1 条未解析类型/);
  p.reply({
    op: "ui-prefs",
    uiPrefs: { showDetailPanel: false, showErrorBanner: true },
  });

  // 保存失败时回滚至上次成功保存的偏好
  p.$("pref-show-error-banner").click();
  assert.equal(p.$("diagnostics").classList.contains("hidden"), true);
  p.reply({ op: "error", message: "存储失败" });
  assert.equal(
    p.$("pref-show-error-banner").getAttribute("aria-checked"),
    "true",
  );
  assert.equal(p.$("diagnostics").classList.contains("hidden"), false);

  // 底部面板隐藏时 focus-endpoint 仅提示，不静默修改开关
  p.receive({
    op: "focus-endpoint",
    operationId: exp.endpoints[0].operation.operationId,
    tab: "debug",
    projectRoot: "/project",
  });
  assert.equal(p.$("pref-show-detail").getAttribute("aria-checked"), "false");
  assert.equal(p.$("detail-panel").classList.contains("hidden"), true);
  assert.match(p.$("status").textContent, /底部接口详情面板已隐藏/);
  p.dom.window.close();
});

test("重启恢复界面显示偏好并立即生效", () => {
  const p = panel({
    op: "config",
    projectRoot: "/project",
    config: {},
    uiPrefs: { showDetailPanel: false, showErrorBanner: false },
    tokenSet: false,
  });
  assert.equal(p.$("pref-show-detail").getAttribute("aria-checked"), "false");
  assert.equal(
    p.$("pref-show-error-banner").getAttribute("aria-checked"),
    "false",
  );
  assert.equal(p.$("detail-panel").classList.contains("hidden"), true);
  assert.equal(
    p.window.document.body.classList.contains("detail-hidden"),
    true,
  );
  p.reply({
    op: "scan",
    export: { ...exp, warnings: ["无法解析类型 Foo（src/Api.java）"] },
  });
  assert.equal(p.$("diagnostics").classList.contains("hidden"), true);
  p.dom.window.close();
});

test("config 下发 focusOperationId 自动定位且 focus-endpoint 回传 focus-ack", () => {
  const p = panel();
  const exp = {
    endpoints: [
      {
        method: "GET",
        path: "/a",
        handler: "Api.a",
        file: "Api.java",
        line: 1,
        operation: {
          operationId: "opA",
          responses: { 200: { description: "OK" } },
        },
      },
      {
        method: "POST",
        path: "/b",
        handler: "Api.b",
        file: "Api.java",
        line: 2,
        operation: {
          operationId: "opB",
          responses: { 200: { description: "OK" } },
        },
      },
    ],
    document: { openapi: "3.0.3", paths: {}, components: { schemas: {} } },
    warnings: [],
    notices: [],
  };
  p.tickContext();
  const ctxReq = p.rawSent.findLast((m) => m.op === "context");
  p.receive({
    op: "config",
    clientId: ctxReq.clientId,
    requestId: ctxReq.requestId,
    projectRoot: "/project",
    config: {},
    tokenSet: false,
    snapshot: {
      projectRoot: "/project",
      export: exp,
      scannedAtMs: Date.now(),
    },
    focusOperationId: "opB",
    focusTab: "debug",
  });
  assert.equal(p.$("url").value.endsWith("/b"), true);
  assert.equal(
    p.window.document
      .querySelector('[data-tab="debug"]')
      .getAttribute("aria-selected"),
    "true",
  );
  p.receive({
    op: "focus-endpoint",
    projectRoot: "/project",
    operationId: "opA",
    tab: "spec",
  });
  assert.equal(
    p.rawSent.some((m) => m.op === "focus-ack" && m.operationId === "opA"),
    true,
  );
  p.dom.window.close();
});

test("A→B→A 切回时按原 activeEndpointIndex 恢复草稿并同步快捷参数框", () => {
  const p = panel();
  const exp = {
    endpoints: [
      {
        method: "GET",
        path: "/a/{id}",
        handler: "Api.a",
        file: "Api.java",
        line: 1,
        operation: {
          operationId: "opA",
          parameters: [{ name: "id", in: "path", schema: { type: "string" } }],
          responses: { 200: { description: "OK" } },
        },
      },
      {
        method: "GET",
        path: "/b/{id}",
        handler: "Api.b",
        file: "Api.java",
        line: 2,
        operation: {
          operationId: "opB",
          parameters: [{ name: "id", in: "path", schema: { type: "string" } }],
          responses: { 200: { description: "OK" } },
        },
      },
    ],
    document: { openapi: "3.0.3", paths: {}, components: { schemas: {} } },
    warnings: [],
    notices: [],
  };
  p.reply({ op: "scan", export: exp });
  p.receive({
    op: "focus-endpoint",
    projectRoot: "/project",
    operationId: "opB",
    tab: "debug",
  });
  p.$("url").value = "http://127.0.0.1:9090/b/42";
  // 点击分组节点修改 activeKey
  p.window.document.querySelector("summary").click();
  // 切到项目 B 再切回 A
  p.tickContext();
  const toB = p.rawSent.findLast((m) => m.op === "context");
  p.receive({
    op: "config",
    clientId: toB.clientId,
    requestId: toB.requestId,
    projectRoot: "/other",
    config: {},
    tokenSet: false,
  });
  p.tickContext();
  const toA = p.rawSent.findLast((m) => m.op === "context");
  p.receive({
    op: "config",
    clientId: toA.clientId,
    requestId: toA.requestId,
    projectRoot: "/project",
    config: {},
    tokenSet: false,
  });
  assert.equal(p.$("url").value, "http://127.0.0.1:9090/b/42");
  const idInput = p
    .$("debug-params")
    .querySelector('input[data-param-name="id"]');
  assert.equal(idInput.value, "42");
  // 编辑路径参数保留自定义 origin
  idInput.value = "99";
  idInput.dispatchEvent(new p.window.Event("input", { bubbles: true }));
  assert.equal(p.$("url").value, "http://127.0.0.1:9090/b/99");
  p.dom.window.close();
});

test("在途 debug 响应在切换接口后写回原接口草稿而非覆盖当前界面", () => {
  const p = panel();
  const exp = {
    endpoints: [
      {
        method: "GET",
        path: "/a",
        handler: "Api.a",
        file: "Api.java",
        line: 1,
        operation: {
          operationId: "opA",
          responses: { 200: { description: "OK" } },
        },
      },
      {
        method: "GET",
        path: "/b",
        handler: "Api.b",
        file: "Api.java",
        line: 2,
        operation: {
          operationId: "opB",
          responses: { 200: { description: "OK" } },
        },
      },
    ],
    document: { openapi: "3.0.3", paths: {}, components: { schemas: {} } },
    warnings: [],
    notices: [],
  };
  p.reply({ op: "scan", export: exp });
  p.$("send").click();
  const debugReq = p.rawSent.findLast((m) => m.op === "debug");
  // 请求返回前切到 opB
  p.receive({
    op: "focus-endpoint",
    projectRoot: "/project",
    operationId: "opB",
    tab: "debug",
  });
  p.receive({
    op: "response",
    clientId: debugReq.clientId,
    requestId: debugReq.requestId,
    projectRoot: "/project",
    response: { status: 200, body: '{"from":"A"}', durationMs: 12 },
  });
  assert.equal(p.$("response").textContent, "尚未发送请求");
  // 切回 opA 应看到其响应
  p.receive({
    op: "focus-endpoint",
    projectRoot: "/project",
    operationId: "opA",
    tab: "debug",
  });
  assert.match(p.$("response").textContent, /"from": "A"/);
  p.dom.window.close();
});

test("未改动接口切换不污染 debugDrafts，空扫描清空调试表单，过期取消不是成功样式", () => {
  const p = panel();
  const exp = {
    endpoints: [
      {
        method: "GET",
        path: "/a",
        handler: "Api.a",
        file: "Api.java",
        line: 1,
        operation: {
          operationId: "opA",
          responses: { 200: { description: "OK" } },
        },
      },
      {
        method: "GET",
        path: "/b",
        handler: "Api.b",
        file: "Api.java",
        line: 2,
        operation: {
          operationId: "opB",
          responses: { 200: { description: "OK" } },
        },
      },
    ],
    document: { openapi: "3.0.3", paths: {}, components: { schemas: {} } },
    warnings: [],
    notices: [],
  };
  p.reply({ op: "scan", export: exp });
  p.receive({
    op: "focus-endpoint",
    projectRoot: "/project",
    operationId: "opB",
    tab: "debug",
  });
  p.$("base_url").value = "http://127.0.0.1:7777";
  p.$("save-debug").click();
  const saveReq = p.rawSent.findLast((m) => m.op === "save-debug");
  p.receive({
    op: "debug-saved",
    clientId: saveReq.clientId,
    requestId: saveReq.requestId,
    projectRoot: "/project",
    module_urls: { "": "http://127.0.0.1:7777" },
    global_headers: "",
  });
  p.receive({
    op: "focus-endpoint",
    projectRoot: "/project",
    operationId: "opA",
    tab: "debug",
  });
  assert.equal(p.$("url").value, "http://127.0.0.1:7777/a");

  // 空扫描清空调试表单
  p.$("scan").click();
  const scanReq = p.rawSent.findLast((m) => m.op === "scan");
  p.receive({
    op: "scan",
    clientId: scanReq.clientId,
    requestId: scanReq.requestId,
    projectRoot: "/project",
    export: {
      endpoints: [],
      document: { openapi: "3.0.3", paths: {}, components: { schemas: {} } },
      warnings: [],
      notices: [],
    },
  });
  assert.equal(p.$("url").value, "");
  assert.equal(p.$("response").textContent, "尚未发送请求");

  // 取消过期确认不显示绿色 success 样式
  p.$("scan").click();
  const confirmHostReq = p.rawSent.findLast((m) => m.op === "scan");
  p.receive({
    op: "confirm-action",
    clientId: confirmHostReq.clientId,
    requestId: confirmHostReq.requestId,
    projectRoot: "/project",
    confirmId: "c1",
    action: "upload",
    title: "确认",
    body: "确认上传？",
  });
  p.$("confirm-cancel").click();
  const cancelReq = p.rawSent.findLast((m) => m.op === "confirm-action");
  p.receive({
    op: "notice",
    clientId: cancelReq.clientId,
    requestId: cancelReq.requestId,
    projectRoot: "/project",
    message: "已取消操作",
  });
  assert.equal(p.$("status").classList.contains("success"), false);
  p.dom.window.close();
});

test("分片 context 响应到达时续期超时避免中途被重试打断", () => {
  const p = panel();
  p.tickContext();
  const ctxReq = p.rawSent.findLast((m) => m.op === "context");
  const payload = JSON.stringify({
    op: "config",
    clientId: ctxReq.clientId,
    requestId: ctxReq.requestId,
    projectRoot: "/other",
    config: {},
    tokenSet: false,
    message: "loaded",
  });
  const mid = Math.floor(payload.length / 2);
  p.advanceClock(2500);
  p.receive({
    op: "chunk",
    clientId: ctxReq.clientId,
    requestId: ctxReq.requestId,
    index: 0,
    total: 2,
    data: payload.slice(0, mid),
  });
  // 距离首片仅 2500ms（距请求发送已 5000ms），不应重发 context
  p.advanceClock(2500);
  p.tickContext();
  assert.equal(p.rawSent.filter((m) => m.op === "context").length, 1);
  p.receive({
    op: "chunk",
    clientId: ctxReq.clientId,
    requestId: ctxReq.requestId,
    index: 1,
    total: 2,
    data: payload.slice(mid),
  });
  assert.equal(p.$("status").textContent, "loaded");
  p.dom.window.close();
});

test("多选模式默认关闭无勾选框，开启后跨 Controller 勾选并批量上传", () => {
  const p = panel();
  p.reply({ op: "scan", export: treeExport() });
  assert.equal(
    p.window.document.querySelectorAll('input[type="checkbox"]').length,
    0,
  );
  p.$("multi-select-toggle").click();
  const cbs = p.window.document.querySelectorAll(".endpoint-row .tree-check");
  assert.ok(cbs.length >= 2);
  cbs[0].click();
  cbs[1].click();
  assert.equal(p.$("multi-select-count").textContent, "已选 2 个");
  p.$("batch-upload").click();
  const req = p.sent.at(-1);
  assert.equal(req.op, "upload");
  assert.equal(req.selected.length, 2);
  p.dom.window.close();
});

test("筛选芯片、变更徽章、吸顶栏、分隔条高度持久化与在线目录分支同步", () => {
  const p = panel();
  const exp = {
    endpoints: [
      {
        method: "GET",
        path: "/ok",
        handler: "Api.ok",
        file: "Api.java",
        line: 1,
        fingerprint: "fp1",
        operation: {
          operationId: "op-ok",
          summary: "正常",
          responses: { 200: { description: "OK" } },
        },
      },
      {
        method: "POST",
        path: "/bad",
        handler: "Api.bad",
        file: "Api.java",
        line: 2,
        fingerprint: "fp2",
        warnings: ["错误"],
        operation: {
          operationId: "op-bad",
          deprecated: true,
          summary: "废弃报错",
          responses: { 200: { description: "OK" } },
        },
      },
    ],
    document: { openapi: "3.0.3", paths: {}, components: { schemas: {} } },
    warnings: ["错误"],
    notices: [],
  };
  p.tickContext();
  const ctxReq = p.rawSent.findLast((m) => m.op === "context");
  p.receive({
    op: "config",
    clientId: ctxReq.clientId,
    requestId: ctxReq.requestId,
    projectRoot: "/project",
    config: { project_id: "123" },
    tokenSet: true,
    syncedFingerprints: { "op-ok": "fp1" },
    snapshot: { projectRoot: "/project", export: exp, scannedAtMs: Date.now() },
  });
  // 变更徽章：op-bad 是新增接口
  assert.equal(p.$("detail-route").textContent, "/ok");
  p.$("filter-errors").click();
  assert.equal(p.window.document.querySelectorAll(".endpoint-row").length, 1);
  p.$("filter-hide-deprecated").click();
  assert.equal(p.window.document.querySelectorAll(".endpoint-row").length, 0);
  p.$("filter-errors").click();
  p.$("filter-hide-deprecated").click();
  p.$("filter-changed").click();
  assert.equal(p.window.document.querySelectorAll(".endpoint-row").length, 1);
  // 分隔条键盘调整高度并持久化
  p.$("split-resizer").dispatchEvent(
    new p.window.KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }),
  );
  assert.equal(p.sent.at(-1).op, "save-ui-prefs");
  assert.ok(p.sent.at(-1).uiPrefs.treeHeightPx >= 120);
  const prefsReq = p.rawSent.findLast((m) => m.op === "save-ui-prefs");
  p.receive({
    op: "ui-prefs",
    clientId: prefsReq.clientId,
    requestId: prefsReq.requestId,
    projectRoot: "/project",
    uiPrefs: prefsReq.uiPrefs,
  });
  // 在线分支与目录填充下拉并同步输入框
  p.$("load-targets").click();
  const tgtReq = p.rawSent.findLast((m) => m.op === "list-targets");
  p.receive({
    op: "targets",
    clientId: tgtReq.clientId,
    requestId: tgtReq.requestId,
    projectRoot: "/project",
    projectId: "123",
    server: "https://api.apifox.com",
    branches: [{ id: "9", name: "dev", is_main: false }],
    endpointFolders: [{ id: "7", name: "订单", path: "业务 / 订单" }],
    schemaFolders: [{ id: "8", name: "DTO", path: "公共 / DTO" }],
    notices: [],
  });
  p.$("branch-select").value = "9";
  p.$("branch-select").dispatchEvent(new p.window.Event("change"));
  assert.equal(p.$("branch").value, "9");
  p.$("endpoint-folder-select").value = "7";
  p.$("endpoint-folder-select").dispatchEvent(new p.window.Event("change"));
  assert.equal(p.$("endpoint_folder").value, "7");
  p.dom.window.close();
});

test("调试 JSON 校验格式化、复制 .http/TS/响应与环境预设", () => {
  const p = panel();
  const exp = {
    endpoints: [
      {
        method: "POST",
        path: "/orders",
        handler: "Order.create",
        file: "Order.java",
        line: 1,
        operation: {
          operationId: "create-order",
          summary: "创建订单",
          requestBody: {
            content: {
              "application/json": {
                schema: { $ref: "#/components/schemas/OrderReq" },
              },
            },
          },
          responses: { 200: { description: "OK" } },
        },
      },
    ],
    document: {
      openapi: "3.0.3",
      paths: {},
      components: {
        schemas: {
          OrderReq: {
            type: "object",
            required: ["id"],
            properties: { id: { type: "integer" } },
          },
        },
      },
    },
    warnings: [],
    notices: [],
  };
  p.reply({ op: "scan", export: exp });
  p.$("header-copy-http").click();
  assert.equal(p.sent.at(-1).op, "copy");
  assert.match(p.sent.at(-1).text, /POST http:\/\/localhost:8080\/orders/);
  const copyHttpReq = p.rawSent.findLast((m) => m.op === "copy");
  p.receive({
    op: "notice",
    clientId: copyHttpReq.clientId,
    requestId: copyHttpReq.requestId,
    projectRoot: "/project",
    message: "已复制",
  });
  p.$("header-copy-ts").click();
  assert.match(p.sent.at(-1).text, /export interface OrderReq/);
  const copyTsReq = p.rawSent.findLast((m) => m.op === "copy");
  p.receive({
    op: "notice",
    clientId: copyTsReq.clientId,
    requestId: copyTsReq.requestId,
    projectRoot: "/project",
    message: "已复制",
  });
  p.$("body").value = '{"id":1';
  p.$("body").dispatchEvent(new p.window.Event("input"));
  assert.equal(p.$("body-hint").classList.contains("hidden"), false);
  p.$("body").value = '{"id":1}';
  p.$("format-debug-json").click();
  assert.equal(p.$("body-hint").classList.contains("hidden"), true);
  assert.equal(p.$("body").value, '{\n  "id": 1\n}');
  // 环境保存
  p.$("debug-env-name").value = "Dev";
  p.$("save-debug-env").click();
  assert.equal(p.sent.at(-1).op, "save-debug");
  assert.equal(p.sent.at(-1).updateModuleDefault, false);
  assert.equal(p.sent.at(-1).debug_envs[0].name, "Dev");
  p.dom.window.close();
});

test("切换调试环境重建请求头并清空旧凭据，按协议/主机/端口隔离认证头", () => {
  const p = panel({
    op: "config",
    projectRoot: "/project",
    config: {
      base_url: "http://localhost:8080",
      global_headers: "",
      debug_envs: [
        {
          name: "EnvA",
          base_url: "https://svc-a.example:8443",
          global_headers: '{"Authorization":"Bearer secret-a"}',
          headers_origin: "https://svc-a.example:8443",
        },
        {
          name: "EnvB",
          base_url: "https://svc-b.example:9443",
          global_headers: "",
        },
      ],
      active_debug_env: "",
    },
    tokenSet: true,
  });
  const exported = {
    endpoints: [
      {
        method: "GET",
        path: "/ping",
        handler: "PingController.ping",
        file: "PingController.java",
        line: 1,
        operation: {
          operationId: "ping",
          summary: "健康检查",
          parameters: [],
          responses: { 200: { description: "OK" } },
        },
      },
    ],
    document: { openapi: "3.0.3", paths: {}, components: { schemas: {} } },
    warnings: [],
    notices: [],
  };
  p.reply({ op: "scan", export: exported });

  // 选择带有 Authorization 的环境 A
  p.$("debug-env-select").value = "EnvA";
  p.$("debug-env-select").dispatchEvent(new p.window.Event("change"));
  assert.equal(p.$("url").value, "https://svc-a.example:8443/ping");
  assert.equal(
    JSON.parse(p.$("headers").value).Authorization,
    "Bearer secret-a",
  );

  // 切换到不同服务、默认请求头留空的环境 B：必须清空旧 Authorization
  p.$("debug-env-select").value = "EnvB";
  p.$("debug-env-select").dispatchEvent(new p.window.Event("change"));
  assert.equal(p.$("url").value, "https://svc-b.example:9443/ping");
  assert.equal(p.$("global_headers").value, "");
  assert.deepEqual(JSON.parse(p.$("headers").value), {});
  p.$("send").click();
  assert.equal(p.sent.at(-1).op, "debug");
  assert.equal(p.sent.at(-1).url, "https://svc-b.example:9443/ping");
  assert.deepEqual(p.sent.at(-1).headers, []);
  p.reply({ op: "response", response: { status: 200, body: "ok" } });

  // 切回 EnvA 再切回模块默认设置（""）：同样清空 Authorization
  p.$("debug-env-select").value = "EnvA";
  p.$("debug-env-select").dispatchEvent(new p.window.Event("change"));
  assert.equal(
    JSON.parse(p.$("headers").value).Authorization,
    "Bearer secret-a",
  );
  p.$("debug-env-select").value = "";
  p.$("debug-env-select").dispatchEvent(new p.window.Event("change"));
  assert.deepEqual(JSON.parse(p.$("headers").value), {});

  // 保存/删除环境不污染模块默认 global_headers
  p.$("debug-env-select").value = "EnvA";
  p.$("debug-env-select").dispatchEvent(new p.window.Event("change"));
  p.$("save-debug-env").click();
  assert.equal(p.sent.at(-1).updateModuleDefault, false);
  p.reply({
    op: "debug-saved",
    module_urls: {},
    global_headers: "",
    debug_envs: p.sent.at(-1).debug_envs,
    active_debug_env: "EnvA",
  });
  p.$("delete-debug-env").click();
  assert.equal(p.sent.at(-1).updateModuleDefault, false);
  assert.equal(p.sent.at(-1).headers, "");
  p.reply({
    op: "debug-saved",
    module_urls: {},
    global_headers: "",
    debug_envs: p.sent.at(-1).debug_envs,
    active_debug_env: "",
  });
  assert.deepEqual(JSON.parse(p.$("headers").value), {});

  // 手动修改 URL 变更端口/协议/主机时自动剥离凭据头但保留非凭据头
  for (const nextUrl of [
    "https://svc-a.example:9443/ping",
    "http://svc-a.example:8443/ping",
    "https://svc-b.example:8443/ping",
  ]) {
    p.$("url").value = "https://svc-a.example:8443/ping";
    p.$("url").dispatchEvent(new p.window.Event("change"));
    p.$("headers").value = JSON.stringify({
      Authorization: "Bearer secret-a",
      Cookie: "sid=1",
      "X-API-Key": "k-1",
      "X-Trace": "trace-1",
    });
    p.$("headers").dispatchEvent(new p.window.Event("input"));

    p.$("url").value = nextUrl;
    p.$("url").dispatchEvent(new p.window.Event("change"));
    assert.deepEqual(JSON.parse(p.$("headers").value), {
      "X-Trace": "trace-1",
    });
  }

  // 未触发 change 直接改 URL 后点击发送：阻止发送并剥离凭据头
  p.$("headers").value = JSON.stringify({
    Authorization: "Bearer secret-a",
    "X-Trace": "trace-2",
  });
  p.$("headers").dispatchEvent(new p.window.Event("input"));
  p.$("url").value = "https://svc-c.example:8443/ping";
  const sentBefore = p.sent.length;
  p.$("send").click();
  assert.equal(p.sent.length, sentBefore);
  assert.deepEqual(JSON.parse(p.$("headers").value), {
    "X-Trace": "trace-2",
  });
  assert.match(p.$("status").textContent, /协议、主机或端口已变更/);
  p.dom.window.close();
});

test("先改请求 URL 再保存环境认证头不向目标服务泄漏旧环境凭据", () => {
  const p = panel({
    op: "config",
    projectRoot: "/project",
    config: {
      base_url: "http://localhost:8080",
      global_headers: "",
      debug_envs: [
        {
          name: "EnvA",
          base_url: "https://svc-a.example:8443",
          global_headers: "",
        },
      ],
      active_debug_env: "EnvA",
    },
    tokenSet: true,
  });
  const exported = {
    endpoints: [
      {
        method: "GET",
        path: "/ping",
        handler: "PingController.ping",
        file: "PingController.java",
        line: 1,
        operation: {
          operationId: "ping",
          summary: "健康检查",
          parameters: [],
          responses: { 200: { description: "OK" } },
        },
      },
      {
        method: "GET",
        path: "/other",
        handler: "PingController.other",
        file: "PingController.java",
        line: 2,
        operation: {
          operationId: "other",
          summary: "其他接口",
          parameters: [],
          responses: { 200: { description: "OK" } },
        },
      },
    ],
    document: { openapi: "3.0.3", paths: {}, components: { schemas: {} } },
    warnings: [],
    notices: [],
  };
  p.reply({ op: "scan", export: exported });
  assert.equal(p.$("url").value, "https://svc-a.example:8443/ping");
  assert.deepEqual(JSON.parse(p.$("headers").value), {});

  // 1. 维护者精确复现：手改下方请求 URL 到 B（保留 {}），再给 A 保存 Authorization
  p.$("url").value = "https://svc-b.example:9443/ping";
  p.$("url").dispatchEvent(new p.window.Event("change"));
  p.$("global_headers").value = '{"Authorization":"Bearer secret-a"}';
  p.$("save-debug").click();
  const saveEnvReq = p.sent.at(-1);
  assert.equal(saveEnvReq.updateModuleDefault, false);
  p.reply({
    op: "debug-saved",
    module_urls: {},
    global_headers: "",
    debug_envs: saveEnvReq.debug_envs,
    active_debug_env: "EnvA",
  });
  assert.equal(p.$("url").value, "https://svc-b.example:9443/ping");
  assert.deepEqual(JSON.parse(p.$("headers").value), {});
  p.$("send").click();
  assert.equal(p.sent.at(-1).op, "debug");
  assert.equal(p.sent.at(-1).url, "https://svc-b.example:9443/ping");
  assert.deepEqual(p.sent.at(-1).headers, []);
  p.reply({ op: "response", response: { status: 200, body: "ok" } });

  // 1b. 同理验证 save-debug-env（覆盖已有 EnvA）
  p.$("reset-debug").click();
  p.$("url").value = "https://svc-b.example:9443/ping";
  p.$("headers").value = "{}";
  p.$("debug-env-name").value = "EnvA";
  p.$("global_headers").value = '{"Authorization":"Bearer secret-a-2"}';
  p.$("save-debug-env").click();
  const saveEnvBtnReq = p.sent.at(-1);
  p.reply({
    op: "debug-saved",
    module_urls: {},
    global_headers: "",
    debug_envs: saveEnvBtnReq.debug_envs,
    active_debug_env: "EnvA",
  });
  assert.equal(p.$("url").value, "https://svc-b.example:9443/ping");
  assert.deepEqual(JSON.parse(p.$("headers").value), {});

  // 2. 模块默认模式：手改请求 URL 到 B，保存默认 Authorization，也不应灌入 B
  p.$("debug-env-select").value = "";
  p.$("debug-env-select").dispatchEvent(new p.window.Event("change"));
  p.$("url").value = "https://svc-b.example:9443/ping";
  p.$("url").dispatchEvent(new p.window.Event("change"));
  p.$("global_headers").value = '{"Authorization":"Bearer local-secret"}';
  p.$("save-debug").click();
  p.reply({
    op: "debug-saved",
    module_urls: {},
    global_headers: '{"Authorization":"Bearer local-secret"}',
  });
  assert.deepEqual(JSON.parse(p.$("headers").value), {});
  p.$("send").click();
  assert.deepEqual(p.sent.at(-1).headers, []);
  p.reply({ op: "response", response: { status: 200, body: "ok" } });

  // 3. 同源自定义查询参数：保存 EnvA 的默认认证头仍可正常同步更新
  p.$("debug-env-select").value = "EnvA";
  p.$("debug-env-select").dispatchEvent(new p.window.Event("change"));
  p.$("reset-debug").click();
  p.$("url").value = "https://svc-a.example:8443/ping?v=2";
  p.$("url").dispatchEvent(new p.window.Event("change"));
  p.$("global_headers").value = '{"Authorization":"Bearer secret-a-same"}';
  p.$("save-debug").click();
  const sameOriginSave = p.sent.at(-1);
  p.reply({
    op: "debug-saved",
    module_urls: {},
    global_headers: "",
    debug_envs: sameOriginSave.debug_envs,
    active_debug_env: "EnvA",
  });
  assert.equal(p.$("url").value, "https://svc-a.example:8443/ping?v=2");
  assert.equal(
    JSON.parse(p.$("headers").value).Authorization,
    "Bearer secret-a-same",
  );

  // 4. 反洗白测试：未触发 change 改 URL 到 B 后编辑无关头 X-Trace，仍不得放行旧 Authorization
  p.$("url").value = "https://svc-b.example:9443/ping";
  p.$("headers").value = JSON.stringify({
    Authorization: "Bearer secret-a-same",
    "X-Trace": "1",
  });
  p.$("headers").dispatchEvent(new p.window.Event("input"));
  const sentBefore = p.sent.length;
  p.$("send").click();
  assert.equal(p.sent.length, sentBefore);
  assert.deepEqual(JSON.parse(p.$("headers").value), { "X-Trace": "1" });

  // 5. 未触发 change 改 URL 到 B 时，copy-curl 与切换接口保存草稿均剥离旧凭据
  p.$("reset-debug").click();
  assert.equal(
    JSON.parse(p.$("headers").value).Authorization,
    "Bearer secret-a-same",
  );
  p.$("url").value = "https://svc-b.example:9443/ping";
  p.$("copy-curl").click();
  assert.doesNotMatch(p.sent.at(-1).text, /secret-a-same/);
  p.reply({ op: "notice", message: "已复制" });

  p.$("list").querySelector('[data-endpoint="1"] .endpoint-title').click();
  p.$("list").querySelector('[data-endpoint="0"] .endpoint-title').click();
  // 跨源草稿不会在 EnvA（默认源 svc-a）中恢复，避免将 B 的草稿或凭据串回 A
  assert.equal(p.$("url").value, "https://svc-a.example:8443/ping");
  p.dom.window.close();
});

test("自动识别端口变化或缺少授权源时剥离凭据，复制 cURL 空白按空对象处理且无效 JSON 停止复制", () => {
  const exported = {
    detected_url: "http://localhost:8080",
    endpoints: [
      {
        method: "GET",
        path: "/ping",
        handler: "PingController.ping",
        file: "PingController.java",
        line: 1,
        operation: {
          operationId: "ping",
          summary: "健康检查",
          parameters: [],
          responses: { 200: { description: "OK" } },
        },
      },
    ],
    document: { openapi: "3.0.3", paths: {}, components: { schemas: {} } },
    warnings: [],
    notices: [],
  };

  // 1. 自动识别模式在 8080 保存凭据，切换到 9090 分支后自动剥离凭据并告警
  const p = panel({
    op: "config",
    projectRoot: "/project",
    config: { base_url: "http://localhost:8080", global_headers: "" },
    tokenSet: true,
  });
  p.reply({ op: "scan", export: exported });
  p.$("debug-env-name").value = "Local";
  p.$("global_headers").value =
    '{"Authorization":"Bearer token-8080","X-Trace":"t1"}';
  p.$("save-debug-env").click();
  const saveReq = p.sent.at(-1);
  assert.equal(saveReq.headersOrigin, "http://localhost:8080");
  assert.equal(saveReq.debug_envs[0].headers_origin, "http://localhost:8080");
  p.reply({
    op: "debug-saved",
    module_urls: {},
    global_headers: "",
    global_headers_origin: "",
    debug_envs: saveReq.debug_envs,
    active_debug_env: "Local",
  });
  assert.equal(
    JSON.parse(p.$("headers").value).Authorization,
    "Bearer token-8080",
  );

  // 同一工作目录切换到 server.port=9090
  p.reply({
    op: "scan",
    export: { ...exported, detected_url: "http://localhost:9090" },
  });
  assert.equal(p.$("url").value, "http://localhost:9090/ping");
  assert.deepEqual(JSON.parse(p.$("headers").value), { "X-Trace": "t1" });
  assert.match(
    p.$("debug-module").textContent,
    /凭据仅授权于 http:\/\/localhost:8080/,
  );
  p.$("send").click();
  assert.deepEqual(p.sent.at(-1).headers, [["X-Trace", "t1"]]);
  p.reply({ op: "response", response: { status: 200, body: "ok" } });
  p.$("copy-curl").click();
  assert.doesNotMatch(p.sent.at(-1).text, /token-8080/);
  p.reply({ op: "notice", message: "已复制" });
  p.$("header-copy-http").click();
  assert.doesNotMatch(p.sent.at(-1).text, /token-8080/);
  p.reply({ op: "notice", message: "已复制" });

  // 用户在 9090 显式重新保存后，授权源更新为 9090 并允许使用凭据
  p.$("save-debug").click();
  const resaveReq = p.sent.at(-1);
  assert.equal(resaveReq.headersOrigin, "http://localhost:9090");
  assert.equal(resaveReq.debug_envs[0].headers_origin, "http://localhost:9090");
  p.reply({
    op: "debug-saved",
    module_urls: {},
    global_headers: "",
    global_headers_origin: "",
    debug_envs: resaveReq.debug_envs,
    active_debug_env: "Local",
  });
  assert.equal(
    JSON.parse(p.$("headers").value).Authorization,
    "Bearer token-8080",
  );
  p.dom.window.close();

  // 2. 自动识别模式缺少 headers_origin 时，即使当前是 8080 也先移除凭据
  const pLegacy = panel({
    op: "config",
    projectRoot: "/project",
    config: {
      base_url: "http://localhost:8080",
      global_headers: "",
      debug_envs: [
        {
          name: "LegacyAuto",
          base_url: "",
          global_headers: '{"Authorization":"Bearer legacy","X-Trace":"t2"}',
        },
      ],
      active_debug_env: "LegacyAuto",
    },
    tokenSet: true,
  });
  pLegacy.reply({ op: "scan", export: exported });
  assert.deepEqual(JSON.parse(pLegacy.$("headers").value), { "X-Trace": "t2" });
  assert.match(pLegacy.$("debug-module").textContent, /缺少授权源/);
  pLegacy.dom.window.close();

  // 3. 维护者复现 #2：复制 cURL 时空白按空对象处理，无效 JSON 停止复制不回退默认认证头
  const pCurl = panel({
    op: "config",
    projectRoot: "/project",
    config: {
      base_url: "http://localhost:8080",
      global_headers: "",
      debug_envs: [
        {
          name: "EnvA",
          base_url: "https://svc-a.example:8443",
          global_headers: '{"Authorization":"Bearer secret-a"}',
          headers_origin: "https://svc-a.example:8443",
        },
      ],
      active_debug_env: "EnvA",
    },
    tokenSet: true,
  });
  pCurl.reply({ op: "scan", export: exported });
  pCurl.$("url").value = "https://svc-b.example:9443/ping";
  pCurl.$("url").dispatchEvent(new pCurl.window.Event("blur"));
  assert.deepEqual(JSON.parse(pCurl.$("headers").value), {});

  pCurl.$("headers").value = " ";
  pCurl.$("copy-curl").click();
  assert.equal(pCurl.sent.at(-1).op, "copy");
  assert.match(pCurl.sent.at(-1).text, /https:\/\/svc-b\.example:9443\/ping/);
  assert.doesNotMatch(pCurl.sent.at(-1).text, /Authorization|secret-a/i);
  pCurl.reply({ op: "notice", message: "已复制" });

  pCurl.$("headers").value = " ";
  pCurl.$("send").click();
  assert.equal(pCurl.sent.at(-1).op, "debug");
  assert.deepEqual(pCurl.sent.at(-1).headers, []);
  pCurl.reply({ op: "response", response: { status: 200, body: "ok" } });

  for (const bad of ["{invalid", "[]"]) {
    pCurl.$("headers").value = bad;
    const before = pCurl.sent.length;
    pCurl.$("copy-curl").click();
    assert.equal(pCurl.sent.length, before);
    assert.equal(pCurl.$("status").classList.contains("error"), true);
  }
  pCurl.dom.window.close();
});

test("双模块旧配置缺少授权源时移除共享凭据，自定义密钥头默认按源隔离", () => {
  const exported = {
    detected_url: "http://localhost:8080",
    endpoints: [
      {
        method: "GET",
        path: "/b",
        module: "mod-b",
        module_path: "mod-b",
        handler: "BController.b",
        file: "mod-b/src/main/java/demo/BController.java",
        line: 1,
        operation: {
          operationId: "op-b",
          summary: "B接口",
          parameters: [],
          responses: { 200: { description: "OK" } },
        },
      },
      {
        method: "GET",
        path: "/a",
        module: "mod-a",
        module_path: "mod-a",
        handler: "AController.a",
        file: "mod-a/src/main/java/demo/AController.java",
        line: 1,
        operation: {
          operationId: "op-a",
          summary: "A接口",
          parameters: [],
          responses: { 200: { description: "OK" } },
        },
      },
    ],
    document: { openapi: "3.0.3", paths: {}, components: { schemas: {} } },
    warnings: [],
    notices: [],
  };

  // 1. 0.1.26 双模块旧配置升级（无 global_headers_origin）：mod-b=9090 与 mod-a=8080 均先移除共享凭据
  const p = panel({
    op: "config",
    projectRoot: "/project",
    config: {
      base_url: "http://localhost:8080",
      module_urls: {
        "mod-a": "http://localhost:8080",
        "mod-b": "http://localhost:9090",
      },
      global_headers:
        '{"Authorization":"Bearer a-only","X-Access-Key":"ak-a","X-Trace":"t1"}',
    },
    tokenSet: true,
  });
  p.reply({ op: "scan", export: exported });
  p.$("expand-all").click();

  // 当前选中 mod-b (9090)：不得从 module_urls 推断授权源
  assert.equal(p.$("url").value, "http://localhost:9090/b");
  assert.deepEqual(JSON.parse(p.$("headers").value), { "X-Trace": "t1" });
  assert.match(p.$("debug-module").textContent, /缺少授权源/);
  p.$("send").click();
  assert.deepEqual(p.sent.at(-1).headers, [["X-Trace", "t1"]]);
  p.reply({ op: "response", response: { status: 200, body: "ok" } });

  // 切换到 mod-a (8080)：未重新确认前同样移除共享凭据
  p.$("list").querySelector('[data-endpoint="1"] .endpoint-title').click();
  assert.equal(p.$("url").value, "http://localhost:8080/a");
  assert.deepEqual(JSON.parse(p.$("headers").value), { "X-Trace": "t1" });

  // 在 mod-a 上显式保存后，仅 8080 获准使用；切回 mod-b (9090) 依然移除
  p.$("save-debug").click();
  const saveReq = p.sent.at(-1);
  assert.equal(saveReq.headersOrigin, "http://localhost:8080");
  p.reply({
    op: "debug-saved",
    module_urls: {
      "mod-a": "http://localhost:8080",
      "mod-b": "http://localhost:9090",
    },
    global_headers: saveReq.headers,
    global_headers_origin: "http://localhost:8080",
  });
  assert.equal(JSON.parse(p.$("headers").value).Authorization, "Bearer a-only");
  assert.equal(JSON.parse(p.$("headers").value)["X-Access-Key"], "ak-a");

  p.$("list").querySelector('[data-endpoint="0"] .endpoint-title').click();
  assert.equal(p.$("url").value, "http://localhost:9090/b");
  assert.deepEqual(JSON.parse(p.$("headers").value), { "X-Trace": "t1" });

  // 2. 自定义密钥头 X-Access-Key 默认按源隔离（blur 与未触发 blur 直接发送）
  p.$("list").querySelector('[data-endpoint="1"] .endpoint-title').click();
  p.$("headers").value = JSON.stringify({
    "X-Access-Key": "ak-a",
    Accept: "application/json",
  });
  p.$("headers").dispatchEvent(new p.window.Event("input"));
  p.$("url").value = "http://localhost:9090/a";
  p.$("url").dispatchEvent(new p.window.Event("blur"));
  assert.deepEqual(JSON.parse(p.$("headers").value), {
    Accept: "application/json",
  });

  p.$("reset-debug").click();
  p.$("url").value = "http://localhost:9090/a";
  const before = p.sent.length;
  p.$("send").click();
  assert.equal(p.sent.length, before);
  assert.equal(
    Object.hasOwn(JSON.parse(p.$("headers").value), "X-Access-Key"),
    false,
  );
  assert.equal(
    Object.hasOwn(JSON.parse(p.$("headers").value), "Authorization"),
    false,
  );
  assert.equal(JSON.parse(p.$("headers").value)["X-Trace"], "t1");
  p.dom.window.close();
});

test("空 URL 往返与失焦前破坏 JSON 均不重绑旧凭据，私有化令牌跨实例阻止自动查询", () => {
  const state = localState("/project", "100");
  state.config.module_urls = { mod: "http://localhost:8080" };
  state.config.global_headers = JSON.stringify({
    Authorization: "Bearer secret-8080",
  });
  state.config.global_headers_origin = "http://localhost:8080";
  const p = panel(state);
  const exported = {
    detected_url: "http://localhost:8080",
    document: { openapi: "3.0.3", components: { schemas: {} } },
    endpoints: [
      {
        module: "mod",
        module_path: "mod",
        controller: "PingController",
        handler: "ping",
        method: "GET",
        path: "/ping",
        file: "PingController.java",
        line: 1,
        warnings: [],
        notices: [],
        operation: {
          operationId: "ping",
          summary: "ping",
          parameters: [],
          responses: { 200: { description: "ok" } },
        },
      },
      {
        module: "mod",
        module_path: "mod",
        controller: "PingController",
        handler: "other",
        method: "GET",
        path: "/other",
        file: "PingController.java",
        line: 2,
        warnings: [],
        notices: [],
        operation: {
          operationId: "other",
          summary: "other",
          parameters: [],
          responses: { 200: { description: "ok" } },
        },
      },
    ],
    warnings: [],
    notices: [],
  };
  p.reply({ op: "scan", export: exported });

  // 1A（无 blur）：清空 URL -> 切走再切回 -> 填入 9090 -> 发送，不得带出 8080 的 Authorization
  assert.equal(
    JSON.parse(p.$("headers").value).Authorization,
    "Bearer secret-8080",
  );
  p.$("url").value = "";
  p.$("list").querySelector('[data-endpoint="1"] .endpoint-title').click();
  p.$("list").querySelector('[data-endpoint="0"] .endpoint-title').click();
  assert.deepEqual(JSON.parse(p.$("headers").value), {});
  p.$("url").value = "http://localhost:9090/ping";
  p.$("url").dispatchEvent(new p.window.Event("blur"));
  p.$("send").click();
  assert.equal(p.sent.at(-1).op, "debug");
  assert.deepEqual(p.sent.at(-1).headers, []);
  p.reply({ op: "response", response: { status: 200, body: "ok" } });

  // 1A（有 blur）：清空 URL 立即触发剥离
  p.$("reset-debug").click();
  p.$("url").value = "";
  p.$("url").dispatchEvent(new p.window.Event("blur"));
  assert.deepEqual(JSON.parse(p.$("headers").value), {});
  p.$("list").querySelector('[data-endpoint="1"] .endpoint-title').click();
  p.$("list").querySelector('[data-endpoint="0"] .endpoint-title').click();
  p.$("url").value = "http://localhost:9090/ping";
  p.$("send").click();
  assert.equal(p.sent.at(-1).op, "debug");
  assert.deepEqual(p.sent.at(-1).headers, []);
  p.reply({ op: "response", response: { status: 200, body: "ok" } });

  // 1B（有 blur）：删掉 JSON 末尾 } -> 改到 9090 并 blur -> 旧请求头应被清空为 {}
  p.$("reset-debug").click();
  const validHeaders = p.$("headers").value;
  p.$("headers").value = validHeaders.slice(0, -1);
  p.$("headers").dispatchEvent(new p.window.Event("input"));
  p.$("url").value = "http://localhost:9090/ping";
  p.$("url").dispatchEvent(new p.window.Event("blur"));
  assert.equal(p.$("headers").value, "{}");

  // 1B（无 blur）：删掉 } -> 改到 9090 不 blur -> 补回 } -> 点击发送，必须拦截并剥离旧凭据
  p.$("reset-debug").click();
  const fullHeaders = p.$("headers").value;
  p.$("headers").value = fullHeaders.slice(0, -1);
  p.$("headers").dispatchEvent(new p.window.Event("input"));
  p.$("url").value = "http://localhost:9090/ping";
  p.$("headers").value = fullHeaders;
  p.$("headers").dispatchEvent(new p.window.Event("input"));
  const beforeSend = p.sent.length;
  p.$("send").click();
  assert.equal(p.sent.length, beforeSend);
  assert.deepEqual(JSON.parse(p.$("headers").value), {});
  assert.match(p.$("status").textContent, /已自动清空旧自定义\/凭据请求头/);
  p.dom.window.close();

  // 2. 私有化令牌按服务器隔离：私服 B 未确认保存令牌、或从私服 A 切到私服 B 地址时，展开项目选择器均不得自动发送 list-projects
  const pb = panel({
    op: "config",
    projectRoot: "/project-b",
    config: {
      private_api_url: "https://priv-b.example",
      project_id: "100",
    },
    tokenSet: false,
    privateTokenSet: false,
    privateTokenServer: "https://priv-b.example",
  });
  pb.$("settings-toggle").click();
  const beforeOpenB = pb.sent.length;
  pb.$("project-trigger").click();
  assert.equal(
    pb.sent.slice(beforeOpenB).some((m) => m.op === "list-projects"),
    false,
  );
  assert.match(pb.$("project-list-status").textContent, /priv-b\.example/);
  assert.match(
    pb.$("token").textContent,
    /未为 https:\/\/priv-b\.example 保存/,
  );
  pb.dom.window.close();

  const pa = panel({
    op: "config",
    projectRoot: "/project-a",
    config: {
      private_api_url: "https://priv-a.example",
      project_id: "100",
    },
    tokenSet: false,
    privateTokenSet: true,
    privateTokenServer: "https://priv-a.example",
  });
  pa.$("settings-toggle").click();
  assert.match(
    pa.$("token").textContent,
    /已为 https:\/\/priv-a\.example 保存/,
  );
  pa.$("private_api_url").value = "https://priv-b.example";
  pa.$("private_api_url").dispatchEvent(new pa.window.Event("input"));
  const beforeOpenA = pa.sent.length;
  pa.$("project-trigger").click();
  assert.equal(
    pa.sent.slice(beforeOpenA).some((m) => m.op === "list-projects"),
    false,
  );
  assert.equal(pa.$("clear-token").classList.contains("hidden"), true);
  assert.match(pa.$("project-list-status").textContent, /priv-b\.example/);
  assert.match(
    pa.$("token").textContent,
    /未为 https:\/\/priv-b\.example 保存/,
  );
  pa.dom.window.close();
});
