--!strict

export type Link = "unpaired" | "connecting" | "retrying" | "connected"

type Message = { [string]: any }

type Transport = { send: (string) -> (), close: () -> () }

type Pairing = { id: string, token: string }

type Connection = {
	open: boolean,
	welcomed: boolean,
	transport: Transport?,
	thread: thread?,
	nonce: string,
	serverNonce: string?,
	secret: string,
	usesCode: boolean,
	lastSeen: number,
}

export type Host = {
	editor: any,
	sessionId: string,
	connect: (onMessage: (string) -> (), onClosed: () -> ()) -> Transport?,
	encode: (any) -> string,
	decode: (string) -> any,
	loadPairing: () -> Pairing?,
	savePairing: (Pairing?) -> (),
	nonce: () -> string,
	random: () -> number,
	clock: () -> number,
	wait: (number) -> (),
	spawn: (...any) -> (),
	placeId: () -> string,
	placeName: () -> string,
	isEdit: () -> boolean,
}

local PROTOCOL = 2
local MAX_RETRY_DELAY = 3
local SILENCE_LIMIT = 30
local NODES_PER_MESSAGE = 1000

local Session = {}
Session.__index = Session

function Session.new(host: Host, tree: any, onUpdate: (any) -> ())
	return setmetatable({
		host = host,
		tree = tree,
		onUpdate = onUpdate,
		link = "unpaired" :: Link,
		notice = nil :: string?,
		window = nil :: string?,
		status = nil :: any,
		worktrees = {} :: { any },
		code = nil :: string?,
		stopped = false,
		sleeping = nil :: thread?,
		connection = nil :: Connection?,
		targets = nil :: { any }?,
		epoch = nil :: string?,
		generations = {} :: { [string]: number },
		stagedOp = nil :: string?,
		staged = {} :: { any },
		queue = {} :: { { connection: Connection, message: Message } },
		working = false,
		nextRequest = 0,
		requests = {} :: { [string]: (any, any) -> () },
	}, Session)
end

export type Session = typeof(Session.new(nil :: any, nil, nil :: any))

function Session.proof(self: Session, role: string, secret: string, client: string, server: string): string
	return self.host.editor.hash(`rxk/{PROTOCOL}\n{role}\n{secret}\n{client}\n{server}`)
end

function Session.setLink(self: Session, link: Link)
	self.link = link
	self.onUpdate(self)
end

function Session.pair(self: Session, code: string)
	self.code = string.gsub(string.upper(code), "[^A-Z0-9]", "")
	self.notice = nil
	local sleeping = self.sleeping
	if sleeping then
		self.sleeping = nil
		self.host.spawn(sleeping)
	end
end

function Session.run(self: Session)
	local attempt = 0
	while not self.stopped do
		local pairing = self.host.loadPairing()
		local code = self.code
		if not code and not pairing then
			self:setLink("unpaired")
			self.sleeping = coroutine.running()
			coroutine.yield()
			continue
		end
		self:setLink(if attempt == 0 then "connecting" else "retrying")
		local welcomed = if code
			then self:connectOnce(code, nil)
			else self:connectOnce((pairing :: Pairing).token, (pairing :: Pairing).id)
		if self.stopped then
			break
		end
		attempt = if welcomed then 1 else math.min(attempt + 1, 5)
		self:setLink("retrying")
		local delay = math.min(MAX_RETRY_DELAY, 0.25 * 2 ^ (attempt - 1))
		self.host.wait(delay * (0.5 + 0.5 * self.host.random()))
	end
end

function Session.stop(self: Session)
	self.stopped = true
	if self.connection then
		self:close(self.connection)
	end
end

function Session.close(self: Session, connection: Connection)
	if not connection.open then
		return
	end
	connection.open = false
	if connection.transport then
		pcall(connection.transport.close)
	end
	if connection.thread then
		self.host.spawn(connection.thread)
	end
end

function Session.connectOnce(self: Session, secret: string, pairingId: string?): boolean
	local connection: Connection = {
		open = true,
		welcomed = false,
		nonce = self.host.nonce(),
		secret = secret,
		usesCode = pairingId == nil,
		lastSeen = self.host.clock(),
	}
	self.connection = connection
	connection.transport = self.host.connect(function(text)
		self:receive(connection, text)
	end, function()
		self:close(connection)
	end)
	if not connection.transport then
		return false
	end
	self:send(connection, {
		t = "hello",
		protocol = PROTOCOL,
		role = "studio",
		nonce = connection.nonce,
		pairing = pairingId,
	})
	self.host.spawn(function()
		while connection.open do
			self.host.wait(SILENCE_LIMIT / 3)
			if self.host.clock() - connection.lastSeen > SILENCE_LIMIT then
				self:close(connection)
			end
		end
	end)
	if connection.open then
		connection.thread = coroutine.running()
		coroutine.yield()
	end

	self.status = nil
	self.window = nil
	self.targets = nil
	self.staged = {}
	self.stagedOp = nil
	local requests = self.requests
	self.requests = {}
	for _, answer in requests do
		answer(nil, { code = "disconnected", message = "The connection to rxk was lost." })
	end
	return connection.welcomed
end

function Session.send(self: Session, connection: Connection, message: Message)
	if not connection.open or not connection.transport then
		return
	end
	local ok = pcall(connection.transport.send, self.host.encode(message))
	if not ok then
		self:close(connection)
	end
end

function Session.receive(self: Session, connection: Connection, text: string)
	if not connection.open then
		return
	end
	connection.lastSeen = self.host.clock()
	local ok, message = pcall(self.host.decode, text)
	if not ok or type(message) ~= "table" then
		self:close(connection)
		return
	end
	local kind = message.t
	if kind == "challenge" and not connection.serverNonce then
		self:authenticate(connection, message)
	elseif kind == "rejected" then
		self:rejected(connection, message.problem)
	elseif kind == "welcome" and connection.serverNonce and not connection.welcomed then
		self:welcome(connection, message)
	elseif not connection.welcomed then
		self:close(connection)
	elseif kind == "ping" then
		self:send(connection, { t = "pong" })
	elseif kind == "choose" then
		self.targets = message.targets
		self.status = nil
		self.window = nil
		self.worktrees = {}
		self.onUpdate(self)
	elseif kind == "state" then
		self.targets = nil
		self.status = message.status
		self.window = message.window
		self.worktrees = message.worktrees
		self.onUpdate(self)
	elseif kind == "response" then
		local answer = self.requests[message.id]
		self.requests[message.id] = nil
		if answer then
			answer(message.result, message.error)
		end
	elseif kind == "snapshot" or kind == "stage" or kind == "apply" then
		self:enqueue(connection, message)
	end
end

function Session.authenticate(self: Session, connection: Connection, message: Message)
	connection.serverNonce = message.nonce
	local digests = {}
	for index, probe in message.probes do
		digests[index] = self.host.editor.hash(probe)
	end
	self:send(connection, {
		t = "auth",
		proof = self:proof("studio", connection.secret, connection.nonce, message.nonce),
		digests = digests,
		session = {
			id = self.host.sessionId,
			placeId = self.host.placeId(),
			name = self.host.placeName(),
			edit = self.host.isEdit(),
		},
	})
end

function Session.rejected(self: Session, connection: Connection, problem: any)
	self.notice = problem.message
	if problem.code == "auth" then
		if connection.usesCode then
			self.code = nil
		else
			self.host.savePairing(nil)
		end
	end
	self:close(connection)
end

function Session.welcome(self: Session, connection: Connection, message: Message)
	local expected =
		self:proof("daemon", connection.secret, connection.nonce, connection.serverNonce :: string)
	if message.proof ~= expected then
		self.notice = "Another program is using rxk's port."
		self:close(connection)
		return
	end
	if message.pairing then
		self.host.savePairing(message.pairing)
		self.code = nil
	end
	if self.epoch ~= message.epoch then
		self.epoch = message.epoch
		self.generations = {}
	end
	connection.welcomed = true
	self.notice = nil
	self:setLink("connected")
	self:modeChanged()
end

function Session.modeChanged(self: Session)
	local connection = self.connection
	if connection and connection.welcomed then
		self:send(connection, {
			t = "mode",
			edit = self.host.isEdit(),
			place = self.host.placeId(),
		})
	end
end

function Session.studioChanged(self: Session)
	local connection = self.connection
	if connection and connection.welcomed and not self.working then
		self:send(connection, { t = "changed" })
	end
end

function Session.request(self: Session, request: Message, answer: (any, any) -> (), target: string?)
	local connection = self.connection
	if not connection or not connection.open or not connection.welcomed then
		answer(nil, { code = "disconnected", message = "rxk is not connected." })
		return
	end
	self.nextRequest += 1
	local id = tostring(self.nextRequest)
	self.requests[id] = answer
	self:send(connection, { t = "request", id = id, target = target, request = request })
end

function Session.enqueue(self: Session, connection: Connection, message: Message)
	table.insert(self.queue, { connection = connection, message = message })
	if self.working then
		return
	end
	self.working = true
	self.host.spawn(function()
		while #self.queue > 0 do
			local item = table.remove(self.queue, 1) :: any
			if item.connection.open then
				local ok, failure = pcall(self.operate, self, item.connection, item.message)
				if not ok then
					self:fail(item.connection, item.message.ctx, tostring(failure), {}, false)
				end
			end
		end
		self.working = false
	end)
end

function Session.fail(
	self: Session,
	connection: Connection,
	ctx: any,
	reason: string,
	conflicts: { any },
	restored: boolean
)
	self:send(connection, {
		t = "failed",
		ctx = ctx,
		reason = reason,
		conflicts = conflicts,
		restored = restored,
	})
end

function Session.refusal(self: Session, ctx: any): string?
	if ctx.session ~= self.host.sessionId or ctx.epoch ~= self.epoch then
		return "this message belongs to another session"
	elseif ctx.generation < (self.generations[ctx.target] or 0) then
		return "a newer switch has replaced this message"
	elseif ctx.place ~= self.host.placeId() then
		return "the place in this window changed"
	end
	return nil
end

function Session.operate(self: Session, connection: Connection, message: Message)
	local ctx = message.ctx
	local refusal = self:refusal(ctx)
	if refusal then
		self:fail(connection, ctx, refusal, {}, true)
		return
	end
	self.generations[ctx.target] = ctx.generation

	if message.t == "snapshot" then
		local nodes, conflicts = self.tree.snapshot(self.host.editor, message)
		self:sendNodes(connection, ctx, nodes, conflicts)
		return
	end
	if self.stagedOp ~= ctx.op then
		self.stagedOp = ctx.op
		self.staged = {}
	end
	table.move(message.ops, 1, #message.ops, #self.staged + 1, self.staged)
	if message.t == "stage" then
		self:send(connection, { t = "staged", ctx = ctx })
		return
	end

	local ops = self.staged
	self.staged = {}
	self.stagedOp = nil
	if #ops ~= message.total then
		self:fail(connection, ctx, "the transfer was incomplete", {}, true)
		return
	end
	local outcome = self.tree.apply(self.host.editor, ops, message.label, function()
		if not self.host.isEdit() then
			return "a playtest started"
		end
		return self:refusal(ctx)
	end)
	if not outcome.ok then
		self:fail(connection, ctx, outcome.reason, outcome.conflicts, outcome.restored)
	elseif message.full then
		local nodes, conflicts = self.tree.snapshot(self.host.editor, message)
		self:sendNodes(connection, ctx, nodes, conflicts)
	else
		self:sendNodes(connection, ctx, self.tree.readback(self.host.editor, ops), {})
	end
end

function Session.sendNodes(
	self: Session,
	connection: Connection,
	ctx: any,
	nodes: { any },
	conflicts: { any }
)
	local first = 1
	repeat
		local last = math.min(first + NODES_PER_MESSAGE - 1, #nodes)
		local isLast = last >= #nodes
		self:send(connection, {
			t = "nodes",
			ctx = ctx,
			nodes = table.move(nodes, first, last, 1, {}),
			conflicts = if isLast then conflicts else {},
			last = isLast,
		})
		first = last + 1
	until isLast
end

return Session
