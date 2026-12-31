local fs = require("@lune/fs")
local process = require("@lune/process")
local task = require("@lune/task")

local Session = require("../src/Session")
local Tree = require("../src/Tree")
local View = require("../src/View")
local support = require("./support")

local BASE = process.args[1]
local service = support.service(BASE)
local run, startDaemon, finish, expect = service.run, service.start, service.finish, support.expect
local MAIN, COMBAT = service.main, `{BASE}/repo/work trees/combat`

local world = support.world()
local root = world.root
local host = support.host(world, { connect = support.connect(service.port) })
local session = Session.new(host, Tree, function() end)
local panel = View.controller(session, function() end)

local function until_(what, accept)
	support.until_(what, session, accept)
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

local ok, failure = xpcall(function()
	run("examples/fixture", { `{BASE}/repo` }, process.cwd)
	run("rxk", { "trust" }, MAIN)
	local code = startDaemon()

	task.spawn(session.run, session)
	session:pair(code)
	until_("the worktree list", function()
		return #session.worktrees == 2
	end)
	support.step("paired, both worktrees listed")

	preview("main")
	press("Switch")
	expect(source("Balance"), "return 100\n", "Balance")
	local shared, balance = root.Shared, root.Balance
	local note = support.instance("StringValue", "DesignerNote", root)
	note.Value = "keep me"
	support.step("main is active")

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
	support.step("combat is active, Shared kept its identity")

	fs.writeFile(`{MAIN}/demo/Balance.luau`, "return 110\n")
	task.wait(0.8)
	expect(source("Balance"), "return 250\n", "an inactive edit")
	press("Previous")
	expect(source("Balance"), "return 110\n", "Balance")
	expect(source("Legacy"), 'return "legacy"\n', "Legacy")
	expect(root:FindFirstChild("Crit"), nil, "Crit")
	expect(note.Parent, root, "DesignerNote parent")
	expect(note.Value, "keep me", "DesignerNote value")
	support.step("previous returned to the latest main")

	press("Previous")
	service.kill()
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
	support.step("a killed daemon recovered combat without input")

	run("rxk", { "switch", "--previous" }, MAIN)
	settled()
	expect(source("Balance"), "return 120\n", "Balance after the CLI switch")
	expect(session.status.active.label, "main", "the panel follows the CLI")
	press("Previous")
	local status = support.decode(run("rxk", { "status", "--json" }, MAIN))
	expect(status.active.label, "combat", "the CLI follows the panel")
	expect(status.revision, session.status.revision, "revision")
	support.step("panel and CLI agree")

	fs.writeFile(`{COMBAT}/demo/Balance.luau`, "return 300\n")
	until_("a live edit", function()
		return source("Balance") == "return 300\n"
	end)
	expect(root.Balance, balance, "Balance identity after every step")
	settled()
	support.step("live edit arrived")

	fs.writeFile(`{COMBAT}/demo/Boot.server.luau`, "return 1\n")
	fs.writeDir(`{COMBAT}/demo/Pack`)
	fs.writeFile(`{COMBAT}/demo/Pack/Child.luau`, "return 1\n")
	until_("a new directory", function()
		return root:FindFirstChild("Boot") and root:FindFirstChild("Pack")
	end)
	settled()
	expect(root.Boot.ClassName, "Script", "Boot")
	local child = root.Pack.Child
	fs.writeFile(`{COMBAT}/demo/Pack/init.luau`, "return 2\n")
	until_("the folder to become a module", function()
		return root.Pack.ClassName == "ModuleScript"
	end)
	settled()
	expect(child.Parent, root.Pack, "Child parent")
	support.step("a folder became a module and kept its child")

	balance.Source = "return 'typed in Studio'\n"
	model = preview("main")
	expect(model.buttons.Switch.enabled, false, "Switch with a conflict")
	expect(string.find(model.preview, "BLOCKED", 1, true) ~= nil, true, model.preview)
	expect(source("Balance"), "return 'typed in Studio'\n", "a Studio edit")
	support.step("a Studio edit blocks the switch")
end, function(message)
	return `{message}\n{debug.traceback()}`
end)

if not ok then
	print(`FAILED {failure}`)
	finish(1)
end
print("end-to-end demo passed")
finish(0)
