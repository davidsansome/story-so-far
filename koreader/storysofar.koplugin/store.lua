--[[
    Offline SQLite reader for <book>.sdr/storysofar.sqlite.
    Uses KOReader's bundled ljsqlite3 for instant, airplane-mode queries.
]]

local json = require("json")
local logger = require("logger")
local SQ3 = require("lua-ljsqlite3/init")

local Store = {}
Store.__index = Store

function Store:open(db_path)
    if not db_path then return nil end
    local ok, conn = pcall(SQ3.open, db_path, "ro")
    if not ok or not conn then
        logger.warn("StorySoFar: failed to open sidecar sqlite:", db_path, conn)
        return nil
    end
    return setmetatable({ path = db_path, conn = conn }, self)
end

function Store:close()
    if self.conn then
        pcall(function() self.conn:close() end)
        self.conn = nil
    end
end

local function safe_json_decode(raw, fallback)
    if not raw or raw == "" then return fallback end
    local ok, val = pcall(json.decode, raw)
    if ok and val ~= nil then return val end
    return fallback
end

local function strip_entity_tags(text)
    if not text or not text:find("%[%[") then return text or "" end
    return (text:gsub("%[%[([^%[%]]+)%]%]", function(inner)
        local pipe = inner:find("|", 1, true)
        if pipe then
            return inner:sub(pipe + 1):match("^%s*(.-)%s*$")
        end
        return inner:match("^%s*(.-)%s*$")
    end))
end

Store.stripEntityTags = strip_entity_tags

function Store:getMeta()
    local meta = {}
    local stmt = self.conn:prepare("SELECT key, value FROM meta")
    if stmt then
        for row in stmt:rows() do
            meta[row[1]] = safe_json_decode(row[2], row[2])
        end
        stmt:close()
    end
    return meta
end

function Store:getLatestGeneratedChapter()
    local stmt = self.conn:prepare("SELECT COALESCE(MAX(story_index), 0) FROM chapter_snapshots")
    local max_ch = 0
    if stmt then
        local row = stmt:step()
        if row and row[1] then
            max_ch = tonumber(row[1]) or 0
        end
        stmt:close()
    end
    return max_ch
end

function Store:getStoryChapters()
    local chapters = {}
    local stmt = self.conn:prepare(
        "SELECT story_index, title, part_title, source_ref, word_count " ..
        "FROM chapters WHERE is_skipped = 0 AND story_index IS NOT NULL ORDER BY story_index ASC"
    )
    if stmt then
        for row in stmt:rows() do
            table.insert(chapters, {
                story_index = tonumber(row[1]) or 0,
                title = row[2] or "",
                part_title = row[3],
                source_ref = row[4] or "",
                word_count = tonumber(row[5]) or 0,
            })
        end
        stmt:close()
    end
    return chapters
end

function Store:getSummaryUpTo(max_ch)
    local latest = self:getLatestGeneratedChapter()
    local effective = math.min(math.max(0, max_ch or 0), latest)

    local story_so_far = ""
    local story_beats = {}
    local prior_series = nil

    local stmt = self.conn:prepare(
        "SELECT story_so_far, story_beats_json, prior_series_summary " ..
        "FROM chapter_snapshots WHERE story_index = ?"
    )
    if stmt then
        stmt:bind(effective)
        local row = stmt:step()
        if row then
            story_so_far = row[1] or ""
            story_beats = safe_json_decode(row[2], {})
            prior_series = row[3]
        end
        stmt:close()
    end

    local recaps = {}
    if effective > 0 then
        local rstmt = self.conn:prepare(
            "SELECT cs.story_index, cs.chapter_recap, c.title, c.part_title " ..
            "FROM chapter_snapshots cs " ..
            "LEFT JOIN chapters c ON c.story_index = cs.story_index AND c.is_skipped = 0 " ..
            "WHERE cs.story_index > 0 AND cs.story_index <= ? " ..
            "ORDER BY cs.story_index DESC"
        )
        if rstmt then
            rstmt:bind(effective)
            for row in rstmt:rows() do
                table.insert(recaps, {
                    story_index = tonumber(row[1]) or 0,
                    chapter_recap = row[2] or "",
                    title = row[3] or ("Chapter " .. tostring(row[1])),
                    part_title = row[4],
                })
            end
            rstmt:close()
        end
    end

    return {
        effective_up_to = effective,
        latest_generated = latest,
        story_so_far = story_so_far,
        story_beats = story_beats,
        prior_series_summary = prior_series,
        chapter_recaps = recaps,
    }
end

function Store:getEntitiesAt(max_ch, opts)
    opts = opts or {}
    local include_minor = opts.include_minor == true
    local category = opts.category
    local query = opts.query and opts.query:lower():match("^%s*(.-)%s*$") or nil
    if query == "" then query = nil end

    local latest = self:getLatestGeneratedChapter()
    local effective = math.min(math.max(0, max_ch or 0), latest)

    local sql = [[
        SELECT es.entity_id, es.canonical_name, es.aliases_json, es.category,
               es.subtype, es.prominence, es.current_status, es.summary_so_far, es.story_index
        FROM entity_snapshots es
        JOIN (
            SELECT entity_id, MAX(story_index) AS max_si
            FROM entity_snapshots
            WHERE story_index <= ?
            GROUP BY entity_id
        ) latest
          ON es.entity_id = latest.entity_id AND es.story_index = latest.max_si
        WHERE es.is_merged_away = 0
        ORDER BY
            CASE es.prominence WHEN 'Major' THEN 1 WHEN 'Secondary' THEN 2 ELSE 3 END,
            es.canonical_name COLLATE NOCASE ASC
    ]]

    local entities = {}
    local categories_set = {}
    local minor_count = 0

    local stmt = self.conn:prepare(sql)
    if stmt then
        stmt:bind(effective)
        for row in stmt:rows() do
            local prominence = row[6] or "Secondary"
            local cat = row[4] or "Lore/Concept"
            categories_set[cat] = true
            if prominence == "Minor" then
                minor_count = minor_count + 1
            end

            local keep = true
            if not include_minor and prominence == "Minor" then
                keep = false
            end
            if keep and category and category ~= "" and cat:lower() ~= category:lower() then
                keep = false
            end

            local aliases = safe_json_decode(row[3], {})
            local status = strip_entity_tags(row[7] or "")
            local summary = strip_entity_tags(row[8] or "")

            if keep and query then
                local haystack = table.concat({
                    row[2] or "",
                    table.concat(aliases, " "),
                    cat,
                    row[5] or "",
                    summary,
                }, " "):lower()
                if not haystack:find(query, 1, true) then
                    keep = false
                end
            end

            if keep then
                table.insert(entities, {
                    entity_id = row[1],
                    canonical_name = row[2] or "",
                    aliases = aliases,
                    category = cat,
                    subtype = row[5],
                    prominence = prominence,
                    current_status = status,
                    summary_so_far = summary,
                    last_updated_chapter = tonumber(row[9]) or 0,
                })
            end
        end
        stmt:close()
    end

    local categories = {}
    for k in pairs(categories_set) do
        table.insert(categories, k)
    end
    table.sort(categories)

    return entities, categories, minor_count
end

function Store:getEntityDetailAt(entity_id, max_ch)
    local latest = self:getLatestGeneratedChapter()
    local effective = math.min(math.max(0, max_ch or 0), latest)

    local stmt = self.conn:prepare(
        "SELECT entity_id, canonical_name, aliases_json, category, subtype, " ..
        "prominence, current_status, summary_so_far, is_merged_away, story_index " ..
        "FROM entity_snapshots WHERE entity_id = ? AND story_index <= ? " ..
        "ORDER BY story_index DESC LIMIT 1"
    )
    if not stmt then return nil end
    stmt:bind(entity_id, effective)
    local row = stmt:step()
    stmt:close()
    if not row or tonumber(row[9]) == 1 then
        return nil
    end

    -- Collect any entity IDs merged into this entity on or before effective
    local all_ids = { entity_id }
    local mstmt = self.conn:prepare(
        "SELECT DISTINCT entity_id FROM entity_snapshots " ..
        "WHERE merged_into_id = ? AND story_index <= ?"
    )
    if mstmt then
        mstmt:bind(entity_id, effective)
        for mrow in mstmt:rows() do
            table.insert(all_ids, mrow[1])
        end
        mstmt:close()
    end

    local placeholders = {}
    for i = 1, #all_ids do placeholders[i] = "?" end

    local timeline = {}
    local ev_sql = string.format(
        "SELECT story_index, chapter_title, event_text FROM entity_events " ..
        "WHERE entity_id IN (%s) AND story_index <= ? ORDER BY story_index DESC, id DESC",
        table.concat(placeholders, ",")
    )
    local estmt = self.conn:prepare(ev_sql)
    if estmt then
        local bind_args = {}
        for _, id in ipairs(all_ids) do table.insert(bind_args, id) end
        table.insert(bind_args, effective)
        estmt:bind(unpack(bind_args))
        for erow in estmt:rows() do
            table.insert(timeline, {
                story_index = tonumber(erow[1]) or 0,
                chapter_title = erow[2] or "",
                event_text = erow[3] or "",
            })
        end
        estmt:close()
    end

    return {
        entity_id = row[1],
        canonical_name = row[2] or "",
        aliases = safe_json_decode(row[3], {}),
        category = row[4] or "Lore/Concept",
        subtype = row[5],
        prominence = row[6] or "Secondary",
        current_status = row[7] or "",
        summary_so_far = row[8] or "",
        last_updated_chapter = tonumber(row[10]) or 0,
        timeline = timeline,
    }
end

local function escape_lua_pattern(s)
    return (s:gsub("([%^%$%(%)%%%.%[%]%*%+%-%?])", "%%%1"))
end

local function contains_whole_term(haystack_lower, term_lower)
    if not term_lower or #term_lower < 3 then return false end
    local pat = "%f[%w]" .. escape_lua_pattern(term_lower) .. "%f[%W]"
    return haystack_lower:find(pat) ~= nil
end

--- Scan current page text for known entities (canonical name or aliases).
function Store:findEntitiesInText(page_text, max_ch)
    if not page_text or page_text == "" then return {} end
    local lower_page = page_text:lower()
    local all_entities = self:getEntitiesAt(max_ch, { include_minor = true })
    local matches = {}
    for _, ent in ipairs(all_entities) do
        local matched = contains_whole_term(lower_page, ent.canonical_name:lower())
        if not matched then
            for _, al in ipairs(ent.aliases or {}) do
                if contains_whole_term(lower_page, al:lower()) then
                    matched = true
                    break
                end
            end
        end
        if matched then
            table.insert(matches, ent)
        end
    end
    return matches
end

--- Match a user's long-pressed / highlighted text against known entities.
function Store:matchHighlightText(selected_text, max_ch)
    if not selected_text then return {} end
    local clean = selected_text:gsub("[%p%s]+", " "):match("^%s*(.-)%s*$"):lower()
    if #clean < 2 then return {} end

    local all_entities = self:getEntitiesAt(max_ch, { include_minor = true })
    local exact = {}
    local partial = {}

    for _, ent in ipairs(all_entities) do
        local cname = ent.canonical_name:lower()
        local is_exact = (cname == clean)
        local is_partial = (not is_exact) and (
            contains_whole_term(cname, clean) or contains_whole_term(clean, cname)
        )

        if not is_exact then
            for _, al in ipairs(ent.aliases or {}) do
                local al_low = al:lower()
                if al_low == clean then
                    is_exact = true
                    break
                elseif not is_partial and (contains_whole_term(al_low, clean) or contains_whole_term(clean, al_low)) then
                    is_partial = true
                end
            end
        end

        if is_exact then
            table.insert(exact, ent)
        elseif is_partial then
            table.insert(partial, ent)
        end
    end

    if #exact > 0 then return exact end
    return partial
end

return Store
