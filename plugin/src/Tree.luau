--!strict

export type Path = { string }

export type Op = {
	p: Path,
	kind: "create" | "update" | "remove",
	c: string,
	before: string?,
	after: string?,
	source: string?,
}

export type Node = { p: Path, c: string, d: string?, x: boolean? }

export type Conflict = { p: Path, reason: string }

export type Editor = {
	hash: (string) -> string,
	service: (string) -> Instance?,
	create: (string) -> Instance,
	setSource: (Instance, string) -> (),
	getSource: (Instance) -> string,
	updateSource: (Instance, (string) -> string?) -> (),
	beginRecording: (string) -> string?,
	finishRecording: (string, boolean) -> (),
}

export type Outcome = { ok: boolean, reason: string?, conflicts: { Conflict }, restored: boolean }

type Index = (Path) -> { Instance }

type Placed = { [string]: Instance }

type Entry = { op: Op, instance: Instance, parent: Instance?, source: string? }

local MAX_REPORTED_CONFLICTS = 200

local Tree = {}

function Tree.canonical(source: string): string
	if string.sub(source, 1, 3) == "\239\187\191" then
		source = string.sub(source, 4)
	end
	if string.find(source, "\r", 1, true) then
		source = string.gsub(string.gsub(source, "\r\n", "\n"), "\r", "\n")
	end
	return source
end

local function key(path: Path): string
	return table.concat(path, "\0")
end

local function display(path: Path): string
	return table.concat(path, ".")
end

local function append(path: Path, name: string): Path
	local child = table.clone(path)
	table.insert(child, name)
	return child
end

local function parentOf(path: Path): Path
	return table.move(path, 1, #path - 1, 1, {})
end

local function isScript(instance: Instance): boolean
	return instance:IsA("LuaSourceContainer")
end

local function isDecorated(instance: Instance): boolean
	return next(instance:GetAttributes()) ~= nil or #instance:GetTags() > 0
end

local function digestOf(editor: Editor, instance: Instance): string?
	if not isScript(instance) then
		return nil
	end
	return editor.hash(Tree.canonical(editor.getSource(instance)))
end

local function newIndex(editor: Editor): Index
	local childrenByParent: { [string]: { [string]: { Instance } } } = {}

	local function find(path: Path): { Instance }
		if #path == 1 then
			local service = editor.service(path[1])
			return if service then { service } else {}
		end
		local parentPath = parentOf(path)
		local parentKey = key(parentPath)
		local byName = childrenByParent[parentKey]
		if not byName then
			byName = {}
			for _, parent in find(parentPath) do
				for _, child in parent:GetChildren() do
					local named = byName[child.Name]
					if named then
						table.insert(named, child)
					else
						byName[child.Name] = { child }
					end
				end
			end
			childrenByParent[parentKey] = byName
		end
		return byName[path[#path]] or {}
	end

	return find
end

local function holds(editor: Editor, index: Index, path: Path, class: string?, digest: string?): boolean
	local found = index(path)
	if class == nil then
		return #found == 0
	end
	return #found == 1 and found[1].ClassName == class and digestOf(editor, found[1]) == digest
end

local function holdsBefore(editor: Editor, index: Index, op: Op): boolean
	return holds(editor, index, op.p, if op.kind == "create" then nil else op.c, op.before)
end

local function holdsAfter(editor: Editor, index: Index, op: Op): boolean
	return holds(editor, index, op.p, if op.kind == "remove" then nil else op.c, op.after)
end

local function describe(instance: Instance, path: Path, editor: Editor): Node
	local readable = utf8.len(path[#path]) ~= nil
	return {
		p = if readable then path else append(parentOf(path), "\u{FFFD}"),
		c = instance.ClassName,
		d = digestOf(editor, instance),
		x = if isDecorated(instance) then true else nil,
	}
end

function Tree.snapshot(editor: Editor, roots: { Path }): ({ Node }, { Conflict })
	local nodes: { Node } = {}
	local conflicts: { Conflict } = {}

	local function walk(parent: Instance, path: Path)
		for _, child in parent:GetChildren() do
			local childPath = append(path, child.Name)
			table.insert(nodes, describe(child, childPath, editor))
			if child:IsA("Folder") or isScript(child) then
				walk(child, childPath)
			end
		end
	end

	local index = newIndex(editor)
	for _, root in roots do
		local found = index(root)
		if #found == 1 and found[1].ClassName == "Folder" then
			walk(found[1], root)
		else
			local reason = if #found == 0
				then "create this Folder in Studio so rxk can manage it"
				elseif #found > 1 then "several instances share this name in Studio"
				else "the managed root must be a Folder"
			table.insert(conflicts, { p = root, reason = reason })
		end
	end
	return nodes, conflicts
end

function Tree.readback(editor: Editor, ops: { Op }): { Node }
	local nodes: { Node } = {}
	local index = newIndex(editor)
	for _, op in ops do
		for _, instance in index(op.p) do
			table.insert(nodes, describe(instance, op.p, editor))
		end
	end
	return nodes
end

local function preflight(editor: Editor, ops: { Op }): ({ Conflict }, Placed)
	local conflicts: { Conflict } = {}
	local placed: Placed = {}
	local index = newIndex(editor)
	local creating: { [string]: boolean } = {}
	local removing: { [string]: boolean } = {}
	for _, op in ops do
		if op.kind == "remove" then
			removing[key(op.p)] = true
		end
	end

	local function block(path: Path, reason: string)
		if #conflicts < MAX_REPORTED_CONFLICTS then
			table.insert(conflicts, { p = path, reason = reason })
		end
	end

	local function checkDescendants(parent: Instance, path: Path)
		for _, child in parent:GetChildren() do
			local childPath = append(path, child.Name)
			if removing[key(childPath)] then
				checkDescendants(child, childPath)
			else
				block(childPath, "rxk does not own this, and its parent would be removed")
			end
		end
	end

	for _, op in ops do
		local found = index(op.p)
		local parentPath = parentOf(op.p)
		placed[key(op.p)] = found[1]
		placed[key(parentPath)] = index(parentPath)[1]
		if #found > 1 then
			block(op.p, "several instances share this name in Studio")
		elseif op.kind == "create" then
			if #found == 1 then
				block(op.p, "already exists in Studio and rxk does not manage it")
			elseif not creating[key(parentPath)] and #index(parentPath) ~= 1 then
				block(parentPath, "the parent is missing or ambiguous in Studio")
			end
			creating[key(op.p)] = true
		elseif #found == 0 then
			block(op.p, "was removed in Studio since the last verified sync")
		elseif found[1].ClassName ~= op.c or digestOf(editor, found[1]) ~= op.before then
			block(op.p, "edited in Studio since the last verified sync")
		elseif op.kind == "remove" then
			if isDecorated(found[1]) then
				block(op.p, "attributes or tags were added in Studio")
			end
			checkDescendants(found[1], op.p)
		end
	end
	return conflicts, placed
end

local function replaceSource(editor: Editor, instance: Instance, expected: string, source: string): string?
	local replaced: string? = nil
	editor.updateSource(instance, function(current)
		if editor.hash(Tree.canonical(current)) ~= expected then
			replaced = nil
			return nil
		end
		replaced = current
		return source
	end)
	return replaced
end

local function perform(editor: Editor, op: Op, placed: Placed, journal: { Entry })
	local name = op.p[#op.p]
	local parent = placed[key(parentOf(op.p))]
	if op.kind == "create" then
		if not parent or parent:FindFirstChild(name) then
			error(`{display(op.p)} was created or lost its parent in Studio during the sync`, 0)
		end
		local instance = editor.create(op.c)
		instance.Name = name
		if op.source then
			editor.setSource(instance, op.source)
		end
		table.insert(journal, { op = op, instance = instance, parent = parent })
		placed[key(op.p)] = instance
		instance.Parent = parent
		return
	end

	local instance = placed[key(op.p)]
	if instance.Parent ~= parent or instance.Name ~= name or digestOf(editor, instance) ~= op.before then
		error(`{display(op.p)} was edited in Studio during the sync`, 0)
	end
	if op.kind == "update" then
		table.insert(journal, { op = op, instance = instance, source = editor.getSource(instance) })
		if not replaceSource(editor, instance, op.before :: string, op.source :: string) then
			error(`{display(op.p)} was edited in Studio during the sync`, 0)
		end
	else
		if #instance:GetChildren() > 0 or isDecorated(instance) then
			error(`{display(op.p)} gained content in Studio during the sync`, 0)
		end
		table.insert(journal, { op = op, instance = instance, parent = parent })
		instance.Parent = nil
	end
end

local function undo(editor: Editor, entry: Entry)
	local op, instance = entry.op, entry.instance
	if op.kind == "create" then
		local isOurs = instance.Parent == entry.parent and digestOf(editor, instance) == op.after
		if isOurs and #instance:GetChildren() == 0 and not isDecorated(instance) then
			instance.Parent = nil
		end
	elseif op.kind == "update" then
		replaceSource(editor, instance, op.after :: string, entry.source :: string)
	elseif instance.Parent == nil and not (entry.parent :: Instance):FindFirstChild(op.p[#op.p]) then
		instance.Parent = entry.parent
	end
end

local function restore(editor: Editor, ops: { Op }, journal: { Entry }): boolean
	for position = #journal, 1, -1 do
		pcall(undo, editor, journal[position])
	end
	local ok, restored = pcall(function()
		local index = newIndex(editor)
		for _, op in ops do
			if not holdsBefore(editor, index, op) then
				return false
			end
		end
		return true
	end)
	return ok and restored
end

function Tree.apply(editor: Editor, ops: { Op }, label: string, guard: () -> string?): Outcome
	local refusal = guard()
	if refusal then
		return { ok = false, reason = refusal, conflicts = {}, restored = true }
	end
	local conflicts, placed = preflight(editor, ops)
	if #conflicts > 0 then
		return { ok = false, reason = "Studio changed", conflicts = conflicts, restored = true }
	end
	if #ops == 0 then
		return { ok = true, conflicts = {}, restored = true }
	end

	local recording = editor.beginRecording(label)
	local journal: { Entry } = {}
	local ok, failure = pcall(function()
		for _, op in ops do
			local blocked = guard()
			if blocked then
				error(blocked, 0)
			end
			perform(editor, op, placed, journal)
		end
		local index = newIndex(editor)
		for _, op in ops do
			if not holdsAfter(editor, index, op) then
				error(`{display(op.p)} does not match after it was written`, 0)
			end
		end
	end)
	if ok then
		if recording then
			editor.finishRecording(recording, true)
		end
		return { ok = true, conflicts = {}, restored = true }
	end
	if recording then
		pcall(editor.finishRecording, recording, false)
	end
	return {
		ok = false,
		reason = tostring(failure),
		conflicts = {},
		restored = restore(editor, ops, journal),
	}
end

return Tree
