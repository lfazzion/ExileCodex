-- Funções auxiliares sobre o PoB já inicializado. Tudo em `exc.*`; chamadas a partir do Rust.
exc = {}

local function recalc()
	build.buildFlag = true
	runCallback("OnFrame")
end
exc.recalc = recalc

local function refresh_build()
	build = __mainObject__.main.modes["BUILD"]
end

-- Build novo e vazio, nível `level`, classe/ascendência pelo nome em inglês ("Witch", "Infernalist").
function exc.new(class, ascend, level)
	if GlobalCache and GlobalCache.cachedData then wipeGlobalCache() end
	__mainObject__.main:SetMode("BUILD", false, "exc")
	runCallback("OnFrame")
	refresh_build()
	if class and class ~= "" then
		local spec = build.spec
		local cid
		for id, c in pairs(spec.tree.classes) do
			if c.name == class then cid = id end
		end
		if not cid then error("classe desconhecida: " .. class) end
		local aid = 0
		if ascend and ascend ~= "" then
			aid = nil
			for id, a in pairs(spec.tree.classes[cid].classes or {}) do
				if a.name == ascend then aid = id end
			end
			if not aid then error("ascendência desconhecida: " .. ascend) end
		end
		spec:SelectClass(cid)
		spec:SelectAscendClass(aid)
		spec:AddUndoState()
		build.characterLevelAutoMode = false
		build.characterLevel = level or 1
		build.configTab:BuildModList()
	end
	recalc()
end

function exc.load_xml(xml, name)
	if GlobalCache and GlobalCache.cachedData then wipeGlobalCache() end
	__mainObject__.main:SetMode("BUILD", false, name or "", xml)
	runCallback("OnFrame")
	refresh_build()
	if not build.calcsTab or not build.calcsTab.mainOutput then
		error("a build não carregou (XML inválido ou versão incompatível)")
	end
	recalc()
end

function exc.export_xml()
	return build:SaveDB("exc")
end

-- Todas as saídas numéricas do cálculo principal (centenas), chaves = nomes internos do PoB.
function exc.stats()
	local out = build.calcsTab.mainOutput
	local r = {}
	for k, v in pairs(out) do
		if type(v) == "number" and v == v and v ~= math.huge and v ~= -math.huge then
			r[k] = v
		end
	end
	-- Tabelas aninhadas relevantes (arma): MainHand.Accuracy etc.
	return r
end

-- Estatísticas da barra lateral do PoB, na ordem e com os rótulos dela: {stat, label, value}.
function exc.display()
	local actor = build.calcsTab.mainEnv.player
	local flags = actor.mainSkill.activeEffect.statSet.skillFlags
	local r = {}
	for _, d in ipairs(build.displayStats) do
		if d.stat and d.label and (not d.flag or flags[d.flag]) and d.stat ~= "SkillDPS" then
			local v = actor.output[d.stat]
			if v and d.childStat and type(v) == "table" then v = v[d.childStat] end
			if type(v) == "number" and ((d.condFunc and d.condFunc(v, actor.output)) or (not d.condFunc and v ~= 0)) then
				r[#r + 1] = { d.stat .. (d.childStat or ""), d.label, v }
			end
		end
	end
	return r
end

function exc.info()
	local spec = build.spec
	local grp = build.skillsTab.socketGroupList[build.mainSocketGroup]
	local main = grp and grp.displaySkillList and grp.displaySkillList[grp.mainActiveSkill]
	local skill = main and main.activeEffect and main.activeEffect.grantedEffect and main.activeEffect.grantedEffect.name or ""
	return {
		class = spec.curClassName or "", ascend = spec.curAscendClassName or "",
		level = build.characterLevel, tree = spec.treeVersion or "",
		points = spec:CountAllocNodes(), skill = skill, group = build.mainSocketGroup or 0,
	}
end

local function node_by_id(id)
	local n = build.spec.nodes[id]
	if not n then error("nó " .. tostring(id) .. " não existe na árvore") end
	return n
end

-- Aloca nós (com o caminho mais curto até a árvore já alocada). Devolve quantos nós ficaram a mais.
function exc.alloc(ids)
	local spec = build.spec
	local before = spec:CountAllocNodes()
	for _, id in ipairs(ids) do
		local n = node_by_id(id)
		if not n.alloc then
			if not n.path then error("nó " .. id .. " não é alcançável a partir da árvore atual") end
			spec:AllocNode(n)
		end
	end
	spec:AddUndoState()
	recalc()
	return spec:CountAllocNodes() - before
end

function exc.dealloc(ids)
	local spec = build.spec
	local before = spec:CountAllocNodes()
	for _, id in ipairs(ids) do
		local n = node_by_id(id)
		if n.alloc then spec:DeallocNode(n) end
	end
	spec:AddUndoState()
	recalc()
	return before - spec:CountAllocNodes()
end

function exc.alloc_list()
	local t = {}
	for id in pairs(build.spec.allocNodes) do t[#t + 1] = id end
	table.sort(t)
	return t
end

-- Busca nós por nome ou texto de stat (case-insensitive, todos os termos). Devolve até `limit`.
function exc.tree_search(query, limit)
	local terms = {}
	for w in query:lower():gmatch("%S+") do terms[#terms + 1] = w end
	local res = {}
	for id, n in pairs(build.spec.tree.nodes) do
		local name = n.dn or n.name or ""
		if name ~= "" and not n.isProxy and n.type ~= "ClassStart" then
			local text = name:lower()
			if n.sd then text = text .. " " .. table.concat(n.sd, " "):lower() end
			local ok = true
			for _, t in ipairs(terms) do
				if not text:find(t, 1, true) then ok = false break end
			end
			if ok then
				local live = build.spec.nodes[id] or n
				res[#res + 1] = {
					id = id, name = name, type = n.type or "", asc = n.ascendancyName or "",
					stats = table.concat(n.sd or {}, "; "), alloc = live.alloc and true or false,
					dist = live.pathDist or (live.path and #live.path) or -1,
				}
			end
		end
	end
	table.sort(res, function(a, b)
		-- exatos no nome primeiro, depois menor distância
		local ea, eb = a.name:lower() == query:lower(), b.name:lower() == query:lower()
		if ea ~= eb then return ea end
		if a.dist ~= b.dist then
			if a.dist < 0 then return false end
			if b.dist < 0 then return true end
			return a.dist < b.dist
		end
		return a.id < b.id
	end)
	local out = {}
	for i = 1, math.min(limit or 20, #res) do out[i] = res[i] end
	return out
end

-- Equipa um item (texto no formato do PoB / Ctrl+C do jogo em inglês) no slot.
function exc.equip(slot, text)
	local it = build.itemsTab
	local s = it.slots[slot]
	if not s then
		local names = {}
		for _, sl in ipairs(it.orderedSlots) do names[#names + 1] = sl.slotName end
		error("slot desconhecido '" .. slot .. "'. Slots: " .. table.concat(names, ", "))
	end
	local item = new("Item"):Item(text)
	if not item.base then error("não consegui interpretar o item (base desconhecida; use texto em inglês)") end
	it:AddItem(item, true)
	s:SetSelItemId(item.id)
	it:PopulateSlots()
	it:AddUndoState()
	recalc()
	return item.name or ""
end

function exc.unequip(slot)
	local s = build.itemsTab.slots[slot]
	if not s then error("slot desconhecido '" .. slot .. "'") end
	s:SetSelItemId(0)
	build.itemsTab:PopulateSlots()
	build.itemsTab:AddUndoState()
	recalc()
end

-- Lista os grupos de gemas e as habilidades ativas de cada um.
function exc.skills()
	local r = {}
	for gi, g in ipairs(build.skillsTab.socketGroupList) do
		local gems = {}
		for _, gem in ipairs(g.gemList) do
			gems[#gems + 1] = (gem.nameSpec or "?") .. (gem.enabled and "" or "(off)")
		end
		local act = {}
		for si, s in ipairs(g.displaySkillList or {}) do
			act[#act + 1] = s.activeEffect and s.activeEffect.grantedEffect and s.activeEffect.grantedEffect.name or "?"
		end
		r[#r + 1] = { index = gi, label = g.label or "", gems = table.concat(gems, ", "), active = table.concat(act, " | "), enabled = g.enabled and true or false }
	end
	return r
end

function exc.set_main_skill(group, skill)
	local groups = build.skillsTab.socketGroupList
	if not groups[group] then error("grupo " .. tostring(group) .. " não existe (" .. #groups .. " grupos)") end
	build.mainSocketGroup = group
	if skill then
		local g = groups[group]
		if not g.displaySkillList or not g.displaySkillList[skill] then error("habilidade " .. skill .. " não existe no grupo") end
		g.mainActiveSkill = skill
	end
	recalc()
end

-- Novo grupo de gemas (ativa + suportes pelo nome em inglês); vira o principal. Devolve o índice do grupo.
function exc.add_skill(names, level)
	local st = build.skillsTab
	local group = { label = "", enabled = true, includeInFullDPS = true, gemList = {}, mainActiveSkill = 1, mainActiveSkillCalcs = 1 }
	for _, name in ipairs(names) do
		group.gemList[#group.gemList + 1] = {
			nameSpec = name, level = level, quality = 0, enabled = true, enableGlobal1 = true, enableGlobal2 = false, count = 1,
			statSet = {}, statSetCalcs = {}, skillMinionSkillStatSetIndexLookup = {}, skillMinionSkillStatSetIndexLookupCalcs = {}, new = level == nil,
		}
	end
	st:ProcessSocketGroup(group)
	for _, g in ipairs(group.gemList) do
		if g.errMsg or not g.gemData then error("gema desconhecida: " .. tostring(g.nameSpec) .. " (use o nome em inglês)") end
	end
	table.insert(st.socketGroupList, group)
	st:UpdateGlobalGemCountAssignments()
	build.mainSocketGroup = #st.socketGroupList
	recalc()
	return #st.socketGroupList
end

function exc.remove_skill(group)
	local st = build.skillsTab
	if not st.socketGroupList[group] then error("grupo " .. group .. " não existe") end
	table.remove(st.socketGroupList, group)
	st:UpdateGlobalGemCountAssignments()
	if build.mainSocketGroup > #st.socketGroupList then build.mainSocketGroup = math.max(#st.socketGroupList, 1) end
	recalc()
end

-- Para cada nó candidato: aloca (com o caminho), lê as estatísticas `keys`, desfaz. Estado final = inicial.
function exc.rank(ids, keys)
	local spec = build.spec
	local res = {}
	local n0 = spec:CountAllocNodes()
	for _, id in ipairs(ids) do
		local n = spec.nodes[id]
		if n and not n.alloc and n.path then
			local before = {}
			for k in pairs(spec.allocNodes) do before[k] = true end
			spec:AllocNode(n)
			local added = {}
			for k in pairs(spec.allocNodes) do if not before[k] then added[#added + 1] = k end end
			recalc()
			local out = build.calcsTab.mainOutput
			local st = {}
			for _, k in ipairs(keys) do st[k] = type(out[k]) == "number" and out[k] or 0 end
			res[#res + 1] = { id = id, cost = #added, stats = st }
			for _, k in ipairs(added) do
				local an = spec.nodes[k]
				if an and an.alloc then spec:DeallocNode(an) end
			end
			if spec:CountAllocNodes() ~= n0 then error("não consegui desfazer a alocação do nó " .. id) end
		end
	end
	recalc()
	return res
end

-- Guarda e restaura builds carregadas (campos do objeto `build`, que o PoB reinicia a cada carga).
-- Serve ao daemon: alternar entre builds já calculadas sem recarregar.
exc.stash = {}

function exc.stash_save(key)
	local t = {}
	for k, v in pairs(build) do t[k] = v end
	exc.stash[key] = t
end

function exc.stash_restore(key)
	local t = exc.stash[key]
	if not t then return false end
	if GlobalCache and GlobalCache.cachedData then wipeGlobalCache() end
	for k in pairs(build) do build[k] = nil end
	for k, v in pairs(t) do build[k] = v end
	exc.stash[key] = nil
	return true
end

function exc.stash_drop(key)
	exc.stash[key] = nil
end
