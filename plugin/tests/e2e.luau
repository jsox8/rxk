local fs = require("@lune/fs")
local process = require("@lune/process")
local task = require("@lune/task")

local Session = require("../src/Session")
local Tree = require("../src/Tree")
local View = require("../src/View")
local support = require("./support")

local BIN = `{process.cwd}target/debug`
local BASE = process.args[1]
if not BASE or fs.isDir(BASE) then
	error("pass a directory that does not exist yet")
end

local port = tostring(math.random(41000, 46999))
local env = { RXK_HOME = `{BASE}/home`, RXK_PORT = port }
local MAIN, COMBAT = `{BASE}/repo/main`, `{BASE}/repo/work trees/combat`

local function run(program, arguments, cwd)
	local result = process.exec(`{BIN}/{program}`, arguments, { cwd = cwd, env = env })
	if not result.ok then
		error(`{program} {table.concat(arguments, " ")}: {result.stdout}{result.stderr}`, 2)
	end
	return result.stdout
end

local daemon
local function startDaemon()
	daemon = process.create(`{BIN}/rxk`, { "dev" }, { cwd = MAIN, env = env })
	local output = ""
	while true do
		output ..= daemon.stdout:read() or error(`rxk dev stopped: {daemon.stderr:readToEnd()}`)
		local code = string.match(output, "pairing code (%w+)")
		if code then
			return code
		end
	end
end

local function finish(code)
	pcall(function()
		daemon:kill()
		daemon:status()
	end)
	process.exit(code)
end

local started = os.clock()
local world = support.world()
local root = world.root
local host = support.host(world, { connect = support.connect(port) })
local session = Session.new(host, Tree, function() end)
local panel = View.controller(session, function() end)

local function until_(what, accept)
	local deadline = os.clock() + 15
	while not accept() do
		if os.clock() > deadline then
			error(`timed out waiting for {what}: {support.encode(session.status or {})}`, 2)
		end
		task.wait(0.01)
	end
end

local function expect(actual, expected, what)
	if actual ~= expected then
		error(`{what}: expected {tostring(expected)}, got {tostring(actual)}`, 2)
	end
end

local function source(name)
	local found = root:FindFirstChild(name)
	return found and found.Source
end

local function settled()
	until_("the panel to settle", function()
		return not panel.choice.busy and session.status ~= nil and session.status.state == "verified"
	end)
	if panel.choice.problem then
		error(panel.choice.problem.message, 2)
	end
end

local function idOf(label)
	for _, worktree in session.worktrees do
		if worktree.label == label then
			return worktree.id
		end
	end
	error(`{label} is not listed`)
end

local function preview(label)
	panel.select(idOf(label))
	until_("a preview", function()
		return not panel.choice.busy
	end)
	return View.describe(session, panel.choice)
end

local function press(name)
	expect(View.describe(session, panel.choice).buttons[name].enabled, true, `{name} is enabled`)
	panel.press(name)
	settled()
end

local function step(name)
	print(string.format("%6.2fs  %s", os.clock() - started, name))
end

local ok, failure = xpcall(function()
	run("examples/fixture", { `{BASE}/repo` }, process.cwd)
	run("rxk", { "trust" }, MAIN)
	local code = startDaemon()

	task.spawn(session.run, session)
	session:pair(code)
	until_("the worktree list", function()
		return #session.worktrees == 2
	end)
	step("paired, both worktrees listed")

	preview("main")
	press("Switch")
	expect(source("Balance"), "return 100\n", "Balance")
	local shared, balance = root.Shared, root.Balance
	local note = support.instance("StringValue", "DesignerNote", root)
	note.Value = "keep me"
	step("main is active")

	local model = preview("combat")
	expect(
		string.find(model.preview, "1 create, 1 update, 1 remove, 1 unchanged", 1, true) ~= nil,
		true,
		model.preview
	)
	expect(source("Balance"), "return 100\n", "previewing writes nothing")
	press("Switch")
	expect(source("Balance"), "return 250\n", "Balance")
	expect(source("Crit"), 'return "crit"\n', "Crit")
	expect(root:FindFirstChild("Legacy"), nil, "Legacy")
	expect(root.Shared, shared, "Shared identity")
	expect(root.Balance, balance, "Balance identity")
	step("combat is active, Shared kept its identity")

	fs.writeFile(`{MAIN}/demo/Balance.luau`, "return 110\n")
	task.wait(0.8)
	expect(source("Balance"), "return 250\n", "an inactive edit")
	press("Previous")
	expect(source("Balance"), "return 110\n", "Balance")
	expect(source("Legacy"), 'return "legacy"\n', "Legacy")
	expect(root:FindFirstChild("Crit"), nil, "Crit")
	expect(note.Parent, root, "DesignerNote parent")
	expect(note.Value, "keep me", "DesignerNote value")
	step("previous returned to the latest main")

	press("Previous")
	daemon:kill()
	until_("the disconnect", function()
		return session.link == "retrying"
	end)
	fs.writeFile(`{COMBAT}/demo/Balance.luau`, "return 275\n")
	startDaemon()
	until_("recovery", function()
		return source("Balance") == "return 275\n"
	end)
	settled()
	expect(session.status.active.label, "combat", "active after the restart")
	fs.writeFile(`{MAIN}/demo/Balance.luau`, "return 120\n")
	task.wait(0.8)
	expect(source("Balance"), "return 275\n", "a late main edit")
	step("a killed daemon recovered combat without input")

	run("rxk", { "switch", "--previous" }, MAIN)
	settled()
	expect(source("Balance"), "return 120\n", "Balance after the CLI switch")
	expect(session.status.active.label, "main", "the panel follows the CLI")
	press("Previous")
	local status = support.decode(run("rxk", { "status", "--json" }, MAIN))
	expect(status.active.label, "combat", "the CLI follows the panel")
	expect(status.revision, session.status.revision, "revision")
	step("panel and CLI agree")

	fs.writeFile(`{COMBAT}/demo/Balance.luau`, "return 300\n")
	until_("a live edit", function()
		return source("Balance") == "return 300\n"
	end)
	expect(root.Balance, balance, "Balance identity after every step")
	settled()
	step("live edit arrived")

	balance.Source = "return 'typed in Studio'\n"
	model = preview("main")
	expect(model.buttons.Switch.enabled, false, "Switch with a conflict")
	expect(string.find(model.preview, "BLOCKED", 1, true) ~= nil, true, model.preview)
	expect(source("Balance"), "return 'typed in Studio'\n", "a Studio edit")
	step("a Studio edit blocks the switch")
end, function(message)
	return `{message}\n{debug.traceback()}`
end)

if not ok then
	print(`FAILED {failure}`)
	finish(1)
end
print("end-to-end demo passed")
finish(0)
