--!strict

type Button = { text: string, enabled: boolean, visible: boolean }

type Row = { id: string, title: string, detail: string, active: boolean, selected: boolean }

export type Choice = {
	selected: string?,
	preview: any,
	expanded: boolean,
	busy: string?,
	problem: any,
}

export type Model = {
	header: string,
	message: string,
	hasProblem: boolean,
	pairing: boolean,
	rows: { Row },
	preview: string,
	buttons: { [string]: Button },
}

local WIDGET_ID = "rxkWorktrees"
local ACTIONS = { "Switch", "TakeOver", "Previous", "Refresh", "Pause" }
local SETTLED = { verified = true, idle = true, blocked = true }

local STATES: { [string]: string } = {
	disconnected = "Waiting for the connected window",
	unbound = "No Studio window is selected",
	paused = "Paused",
	playtest = "Waiting for the playtest to end",
	idle = "Connected, no worktree chosen yet",
	recovering = "Recovering",
	syncing = "Syncing",
	switching = "Switching",
	blocked = "Blocked",
	verified = "In sync",
}

local BUILDS: { [string]: string } = {
	untrusted = "build not approved",
	building = "building",
	succeeded = "build passed",
	failed = "BUILD FAILED",
}

local SYMBOLS: { [string]: string } = { create = "+", update = "~", replace = "^", remove = "-" }

local View = {}

local function shortPath(path: string): string
	local parts = string.split(path, "/")
	return if #parts <= 3 then path else `…/{parts[#parts - 1]}/{parts[#parts]}`
end

local function describeProblem(problem: any): string
	local lines = { problem.message }
	for index, path in problem.paths or {} do
		if index > 5 then
			table.insert(lines, `… and {#problem.paths - 5} more`)
			break
		elseif not string.find(problem.message, path, 1, true) then
			table.insert(lines, path)
		end
	end
	if problem.action then
		table.insert(lines, problem.action)
	end
	return table.concat(lines, "\n")
end

local function describeHeader(session: any): string
	if session.link == "unpaired" then
		return "Not paired"
	elseif session.link ~= "connected" then
		return "Looking for rxk on this computer…"
	end
	local status = session.status
	if session.targets then
		return "Which target is this window?"
	elseif not status then
		return "Connected"
	end
	local active = `Active: {if status.active then status.active.label else "none"}`
	if session.window == "available" then
		return `Target: {status.target}\nIn use: {status.place or "no window yet"}\n{active}`
	end
	local state = STATES[status.state] or status.state
	if status.step then
		state ..= `: {status.step}`
	end
	return table.concat({
		`Target: {status.target}`,
		`Place: {status.place or "none"}`,
		active,
		`State: {state}`,
		`Verified revision: {status.revision}`,
	}, "\n")
end

local function describeRow(worktree: any, choice: Choice): Row
	local details = { shortPath(worktree.path) }
	if worktree.dirty then
		table.insert(details, "uncommitted changes")
	end
	local build = BUILDS[worktree.build.state]
	if build then
		table.insert(details, build)
	end
	if worktree.previous then
		table.insert(details, "previous")
	end
	return {
		id = worktree.id,
		title = if worktree.active then `● ACTIVE  {worktree.label}` else `○ {worktree.label}`,
		detail = table.concat(details, " · "),
		active = worktree.active,
		selected = worktree.id == choice.selected,
	}
end

local function describeTarget(target: any): Row
	return {
		id = target.name,
		title = `Use for {target.name}`,
		detail = if target.placeId then `only place {target.placeId}` else "any place",
		active = false,
		selected = false,
	}
end

local function describePreview(choice: Choice): string
	local preview = choice.preview
	if not preview then
		return "Select a worktree to preview it. Nothing changes until you press Switch."
	end
	local matching = preview.matching or 0
	local lines = {
		`{if preview.from then preview.from.label else "nothing"} → {preview.to.label}`,
		`{preview.create} create, {preview.update} update, {preview.remove} remove, {preview.unchanged} unchanged`,
	}
	if (preview.replace or 0) > 0 then
		table.insert(lines, `{preview.replace} (^) change class and keep their children`)
	end
	for _, notice in preview.notices or {} do
		table.insert(lines, `Note: {notice}`)
	end
	for _, conflict in preview.conflicts do
		table.insert(lines, `BLOCKED  {conflict}`)
	end
	if choice.expanded then
		for _, change in preview.changes do
			table.insert(lines, `{SYMBOLS[change.kind]} {change.path}`)
		end
		if preview.hidden_changes > 0 then
			table.insert(lines, `… and {preview.hidden_changes} more`)
		end
		for _, path in preview.matching_paths or {} do
			table.insert(lines, `= {path}`)
		end
		if matching > #(preview.matching_paths or {}) then
			table.insert(lines, `… and {matching - #preview.matching_paths} more`)
		end
	end
	if matching > 0 then
		table.insert(
			lines,
			`{matching} (=) already here and identical, but not managed by rxk, so later edits will block.`
		)
		if not choice.expanded then
			table.insert(lines, "Show affected paths to take them over.")
		end
	end
	return table.concat(lines, "\n")
end

function View.describe(session: any, choice: Choice): Model
	local status = session.status
	local connected = session.link == "connected" and status ~= nil
	local active = connected and session.window == "active"
	local ready = active and not choice.busy and SETTLED[status.state] == true
	local preview = choice.preview
	local problem = if active then status.problem or choice.problem or status.lastFailure else choice.problem

	local message = ""
	if session.notice then
		message = session.notice
	elseif choice.busy then
		message = choice.busy
	elseif problem then
		message = describeProblem(problem)
	elseif connected and not active then
		message = "rxk is not writing to this window."
	elseif active and #(status.notices or {}) > 0 then
		message = table.concat(status.notices, "\n")
	elseif session.targets then
		message =
			"rxk.json has several targets, and none is set to this place. Nothing is written until you choose."
	elseif session.link == "unpaired" then
		message = "Run rxk dev, then enter the pairing code it shows."
	end

	local rows = {}
	for index, worktree in if connected then session.worktrees else {} do
		rows[index] = describeRow(worktree, choice)
	end
	for index, target in session.targets or {} do
		rows[index] = describeTarget(target)
	end

	local paused = connected and status.paused
	local matching = if preview then preview.matching or 0 else 0
	local switchable = ready and preview ~= nil and #preview.conflicts == 0
	return {
		header = describeHeader(session),
		message = message,
		hasProblem = session.notice ~= nil or (problem ~= nil and not choice.busy),
		pairing = session.link == "unpaired",
		rows = rows,
		preview = if active then describePreview(choice) else "",
		buttons = {
			Switch = {
				text = "Switch",
				visible = true,
				enabled = switchable,
			},
			TakeOver = {
				text = `Switch and take over {matching} identical`,
				visible = matching > 0 and choice.expanded,
				enabled = switchable and matching > 0 and choice.expanded,
			},
			Previous = {
				text = if connected and status.previous
					then `Previous: {status.previous.label}`
					else "Previous",
				visible = true,
				enabled = ready and status.previous ~= nil,
			},
			Refresh = { text = "Refresh", visible = true, enabled = connected and not choice.busy },
			Pause = {
				text = if paused then "Resume" else "Pause",
				visible = true,
				enabled = active and not choice.busy,
			},
			Retry = {
				text = "Retry",
				visible = active and problem ~= nil,
				enabled = active and not choice.busy and not paused,
			},
			Claim = {
				text = if connected and status.active
					then `Use this window and write {status.active.label}`
					else "Use this window",
				visible = connected and session.window == "available",
				enabled = connected and not choice.busy,
			},
			Paths = {
				text = if choice.expanded then "Hide affected paths" else "Show affected paths",
				visible = preview ~= nil and (#preview.changes > 0 or matching > 0),
				enabled = true,
			},
		},
	}
end

function View.controller(session: any, onChange: () -> ())
	local choice: Choice = { expanded = false }
	local controller = { choice = choice }

	local function run(label: string, request: any, done: (any) -> (), target: string?)
		if choice.busy then
			return
		end
		choice.busy = label
		choice.problem = nil
		onChange()
		session:request(request, function(result, problem)
			choice.busy = nil
			if problem then
				choice.problem = problem
				if problem.preview then
					choice.preview = problem.preview
				end
			else
				done(result)
			end
			onChange()
		end, target)
	end

	function controller.select(id: string)
		if session.targets then
			run("Connecting this window…", { method = "claim" }, function() end, id)
			return
		end
		if choice.busy or session.window ~= "active" then
			return
		end
		choice.selected = id
		choice.preview = nil
		run("Preparing the preview…", { method = "preview", checkout = id }, function(preview)
			choice.preview = preview
		end)
	end

	local function switched()
		choice.selected = nil
		choice.preview = nil
	end

	local function switch(takeOver: boolean)
		local request = {
			method = "switch",
			checkout = choice.selected,
			token = choice.preview.token,
			take_over = takeOver,
		}
		run("Switching…", request, switched)
	end

	local handlers = {
		Switch = function()
			switch(false)
		end,
		TakeOver = function()
			switch(true)
		end,
		Previous = function()
			run("Switching to the previous worktree…", { method = "switch" }, switched)
		end,
		Refresh = function()
			run("Refreshing…", { method = "worktree_list" }, function(worktrees)
				session.worktrees = worktrees
				if choice.selected then
					controller.select(choice.selected)
				end
			end)
		end,
		Pause = function()
			local method = if session.status.paused then "resume" else "pause"
			run("Working…", { method = method }, function() end)
		end,
		Retry = function()
			run("Retrying…", { method = "retry" }, function() end)
		end,
		Claim = function()
			run("Connecting this window…", { method = "claim" }, function() end)
		end,
		Paths = function()
			choice.expanded = not choice.expanded
			onChange()
		end,
	}

	function controller.press(name: string)
		if View.describe(session, choice).buttons[name].enabled then
			handlers[name]()
		end
	end

	return controller
end

function View.mount(plugin: Plugin, session: any): (any) -> ()
	local info = DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Right, false, false, 320, 480, 240, 240)
	local widget = plugin:CreateDockWidgetPluginGuiAsync(WIDGET_ID, info)
	widget.Name = WIDGET_ID
	widget.Title = "rxk"

	local toggle = plugin:CreateToolbar("rxk"):CreateButton(WIDGET_ID, "Switch Git worktrees", "", "rxk")
	toggle.ClickableWhenViewportHidden = true
	toggle.Click:Connect(function()
		widget.Enabled = not widget.Enabled
	end)
	widget:GetPropertyChangedSignal("Enabled"):Connect(function()
		toggle:SetActive(widget.Enabled)
	end)
	toggle:SetActive(widget.Enabled)

	local studio = settings().Studio
	local colors: { [Instance]: { [string]: Enum.StudioStyleGuideColor } } = {}

	local function paint(instance: Instance, property: string, color: Enum.StudioStyleGuideColor)
		colors[instance] = colors[instance] or {}
		colors[instance][property] = color;
		(instance :: any)[property] = studio.Theme:GetColor(color)
	end

	local order = 0
	local function add(class: string, parent: Instance, properties: { [string]: any }): any
		order += 1
		local instance = Instance.new(class :: any) :: any
		instance.LayoutOrder = order
		instance.BorderSizePixel = 0
		instance.AutomaticSize = Enum.AutomaticSize.Y
		instance.Size = UDim2.fromScale(1, 0)
		if instance:IsA("GuiObject") and class ~= "Frame" and class ~= "ScrollingFrame" then
			instance.Font = Enum.Font.SourceSans
			instance.TextSize = 16
			instance.TextWrapped = true
			instance.TextXAlignment = Enum.TextXAlignment.Left
			instance.TextYAlignment = Enum.TextYAlignment.Top
			paint(instance, "TextColor3", Enum.StudioStyleGuideColor.MainText)
		end
		for property, value in properties do
			instance[property] = value
		end
		instance.Parent = parent
		return instance
	end

	local function pad(parent: Instance, size: number)
		local padding = Instance.new("UIPadding")
		padding.PaddingTop = UDim.new(0, size)
		padding.PaddingBottom = UDim.new(0, size)
		padding.PaddingLeft = UDim.new(0, size)
		padding.PaddingRight = UDim.new(0, size)
		padding.Parent = parent
	end

	local function stack(parent: Instance)
		local layout = Instance.new("UIListLayout")
		layout.SortOrder = Enum.SortOrder.LayoutOrder
		layout.Padding = UDim.new(0, 6)
		layout.Parent = parent
	end

	local page = add("ScrollingFrame", widget, {
		Size = UDim2.fromScale(1, 1),
		AutomaticSize = Enum.AutomaticSize.None,
		AutomaticCanvasSize = Enum.AutomaticSize.Y,
		CanvasSize = UDim2.new(),
		ScrollingDirection = Enum.ScrollingDirection.Y,
		ScrollBarThickness = 8,
	})
	paint(page, "BackgroundColor3", Enum.StudioStyleGuideColor.MainBackground)
	pad(page, 8)
	stack(page)

	local controller: any
	local render: () -> ()

	local function button(name: string): any
		local instance = add("TextButton", page, { Name = name })
		pad(instance, 6)
		instance.Activated:Connect(function()
			controller.press(name)
		end)
		return instance
	end

	local header = add("TextLabel", page, { Name = "Header", BackgroundTransparency = 1 })
	local message = add("TextLabel", page, { Name = "Message", BackgroundTransparency = 1 })
	local code = add("TextBox", page, {
		Name = "PairingCode",
		PlaceholderText = "Pairing code, then Enter",
		Text = "",
		ClearTextOnFocus = false,
	})
	paint(code, "BackgroundColor3", Enum.StudioStyleGuideColor.InputFieldBackground)
	pad(code, 6)
	code.FocusLost:Connect(function(enterPressed: boolean)
		if enterPressed and code.Text ~= "" then
			session:pair(code.Text)
			code.Text = ""
		end
	end)
	local buttons: { [string]: any } = { Claim = button("Claim"), Retry = button("Retry") }
	local list = add("Frame", page, { Name = "Worktrees", BackgroundTransparency = 1 })
	stack(list)
	local preview = add("TextLabel", page, { Name = "Preview", BackgroundTransparency = 1 })
	buttons.Paths = button("Paths")
	for _, name in ACTIONS do
		buttons[name] = button(name)
	end
	local rows: { any } = {}

	local function setRow(index: number, row: Row)
		local instance = rows[index]
		if not instance then
			instance = add("TextButton", list, { Name = "Worktree" })
			pad(instance, 6)
			instance.Activated:Connect(function()
				controller.select(instance:GetAttribute("Checkout"))
			end)
			rows[index] = instance
		end
		instance:SetAttribute("Checkout", row.id)
		instance.Text = `{if row.selected then "▸ " else ""}{row.title}\n{row.detail}`
		instance.Font = if row.active then Enum.Font.SourceSansBold else Enum.Font.SourceSans
		paint(
			instance,
			"BackgroundColor3",
			if row.selected
				then Enum.StudioStyleGuideColor.CurrentMarker
				else Enum.StudioStyleGuideColor.Button
		)
	end

	function render()
		local model = View.describe(session, controller.choice)
		header.Text = model.header
		message.Text = model.message
		message.Visible = model.message ~= ""
		paint(
			message,
			"TextColor3",
			if model.hasProblem
				then Enum.StudioStyleGuideColor.ErrorText
				else Enum.StudioStyleGuideColor.MainText
		)
		code.Visible = model.pairing
		preview.Text = model.preview
		for index, row in model.rows do
			setRow(index, row)
		end
		for index = #rows, #model.rows + 1, -1 do
			colors[rows[index]] = nil
			rows[index]:Destroy()
			rows[index] = nil
		end
		for name, state in model.buttons do
			local instance = buttons[name]
			instance.Text = state.text
			instance.Visible = state.visible
			instance.Active = state.enabled
			instance.AutoButtonColor = state.enabled
			paint(instance, "BackgroundColor3", Enum.StudioStyleGuideColor.Button)
			paint(
				instance,
				"TextColor3",
				if state.enabled
					then Enum.StudioStyleGuideColor.ButtonText
					else Enum.StudioStyleGuideColor.DimmedText
			)
		end
	end

	controller = View.controller(session, function()
		render()
	end)
	studio.ThemeChanged:Connect(function()
		for instance, properties in colors do
			for property, color in properties do
				(instance :: any)[property] = studio.Theme:GetColor(color)
			end
		end
	end)
	render()
	return render
end

return View
