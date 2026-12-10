--[[
    StorySoFar KOReader Plugin
    - Auto-matches the open book against your StorySoFar PC server
    - Caches <book>.sdr/storysofar.sqlite locally for instant offline reading
    - Auto-detects your current chapter for zero-spoiler recaps
    - Surfaces "On This Page" characters & objects in the Tools menu
    - Adds instant long-press highlight lookup directly to KOReader's highlight popup
]]

local ButtonDialog = require("ui/widget/buttondialog")
local DataStorage = require("datastorage")
local DictQuickLookup = require("ui/widget/dictquicklookup")
local Dispatcher = require("dispatcher")
local InfoMessage = require("ui/widget/infomessage")
local InputDialog = require("ui/widget/inputdialog")
local Menu = require("ui/widget/menu")
local NetworkMgr = require("ui/network/manager")
local UIManager = require("ui/uimanager")
local WidgetContainer = require("ui/widget/container/widgetcontainer")
local lfs = require("libs/libkoreader-lfs")
local logger = require("logger")
local util = require("util")
local _ = require("gettext")

local Store = require("store")
local Sync = require("sync")
local UI = require("ui")

local StorySoFar = WidgetContainer:extend{
    name = "storysofar",
    is_doc_only = true,
}

local _active_plugin = nil
local _dict_hook_installed = false

function StorySoFar:init()
    _active_plugin = self
    self._auto_upload_attempted = false
    self._auto_upload_task = nil
    self.ui.menu:registerToMainMenu(self)
    self:registerDispatcherActions()
    self:registerHighlightHook()
    self:registerDictionaryHook()
end

function StorySoFar:onReaderReady()
    self:scheduleAutoUpload(1.5)
end

function StorySoFar:onNetworkConnected()
    if not self._auto_upload_attempted then
        self:scheduleAutoUpload(2.0)
    end
end

function StorySoFar:onCloseDocument()
    if self._auto_upload_task then
        UIManager:unschedule(self._auto_upload_task)
        self._auto_upload_task = nil
    end
    if _active_plugin == self then
        _active_plugin = nil
    end
end

function StorySoFar:registerDispatcherActions()
    Dispatcher:registerAction("storysofar_recap", {
        category = "none",
        event = "StorySoFarShowRecap",
        title = _("StorySoFar: Story So Far"),
        reader = true,
    })
    Dispatcher:registerAction("storysofar_entities", {
        category = "none",
        event = "StorySoFarShowEntities",
        title = _("StorySoFar: Characters & Objects"),
        reader = true,
    })
    Dispatcher:registerAction("storysofar_on_page", {
        category = "none",
        event = "StorySoFarShowOnPage",
        title = _("StorySoFar: On This Page"),
        reader = true,
    })
end

function StorySoFar:onStorySoFarShowRecap()
    UI.showStorySoFar(self)
    return true
end

function StorySoFar:onStorySoFarShowEntities()
    UI.showEntitiesMenu(self)
    return true
end

function StorySoFar:onStorySoFarShowOnPage()
    local store = self:openStore()
    if not store then
        self:promptSyncIfMissing()
        return true
    end
    local max_ch = self:getSpoilerChapter(store)
    local matches = store:findEntitiesInText(self:getCurrentPageText(), max_ch)
    store:close()
    if #matches == 1 then
        UI.showEntityDetail(self, matches[1].entity_id)
    elseif #matches > 1 then
        UI.showMatchChooser(self, matches, _("On This Page"))
    else
        UIManager:show(InfoMessage:new{
            text = _("No tracked characters or objects detected on this page."),
            timeout = 2,
        })
    end
    return true
end

-- ---------------------------------------------------------------------------
-- Settings & Sidecar Paths
-- ---------------------------------------------------------------------------

function StorySoFar:getServerUrl()
    return G_reader_settings:readSetting("storysofar_server_url") or "http://192.168.1.100:8000"
end

function StorySoFar:hasConfiguredServerUrl()
    local url = G_reader_settings:readSetting("storysofar_server_url")
    return type(url) == "string" and url:match("^%s*(.-)%s*$") ~= ""
end

function StorySoFar:isAutoUploadEnabled()
    return G_reader_settings:nilOrTrue("storysofar_auto_upload")
end

function StorySoFar:isUploadableBookFile(file)
    if not file or file == "" then return false end
    local lower = file:lower()
    if not (lower:match("%.epub$") or lower:match("%.kfx$") or lower:match("%.kfx%-zip$")) then
        return false
    end
    return lfs.attributes(file, "mode") == "file"
end

function StorySoFar:getApiToken()
    return G_reader_settings:readSetting("storysofar_api_token") or ""
end

function StorySoFar:getRecentWindow()
    return tonumber(G_reader_settings:readSetting("storysofar_recent_window")) or 2
end

function StorySoFar:getSidecarPath()
    if self.ui and self.ui.doc_settings then
        local sdr_dir = self.ui.doc_settings.doc_sidecar_dir
        if sdr_dir and sdr_dir ~= "" then
            return sdr_dir .. "/storysofar.sqlite"
        end
    end
    local cache_dir = DataStorage:getDataDir() .. "/storysofar_cache"
    local saved_id = self.ui and self.ui.doc_settings and self.ui.doc_settings:readSetting("storysofar_book_id")
    if saved_id and saved_id ~= "" then
        return cache_dir .. "/" .. saved_id .. ".sqlite"
    end
    local file = self.ui and self.ui.document and self.ui.document.file or "unknown"
    local safe = (file:match("([^/\\]+)$") or "book"):gsub("[^%w._-]", "_")
    return cache_dir .. "/" .. safe .. ".sqlite"
end

function StorySoFar:hasLocalSidecar()
    local p = self:getSidecarPath()
    return p ~= nil and lfs.attributes(p, "mode") == "file"
end

function StorySoFar:openStore()
    if not self:hasLocalSidecar() then return nil end
    return Store:open(self:getSidecarPath())
end

-- ---------------------------------------------------------------------------
-- Current Page Text & Chapter Auto-Detection (Zero Spoilers)
-- ---------------------------------------------------------------------------

function StorySoFar:getCurrentPageNumber()
    if self.ui and self.ui.getCurrentPage then
        local ok, p = pcall(function() return self.ui:getCurrentPage() end)
        if ok and type(p) == "number" and p >= 1 then
            return p
        end
    end
    if self.ui and self.ui.paging and self.ui.paging.current_page then
        return self.ui.paging.current_page
    end
    if self.ui and self.ui.document and self.ui.document.getCurrentPage then
        local ok, p = pcall(function() return self.ui.document:getCurrentPage() end)
        if ok and type(p) == "number" and p >= 1 then
            return p
        end
    end
    if self.ui and self.ui.view and self.ui.view.state and self.ui.view.state.page then
        return self.ui.view.state.page
    end
    return 1
end

function StorySoFar:getCurrentPageText()
    if not self.ui or not self.ui.document then return "" end
    local doc = self.ui.document

    -- CREngine (EPUB / FB2 / MOBI)
    if doc.getTextFromXPointers then
        local ok, text = pcall(function()
            local start_xp = doc:getXPointer()
            local next_page = self:getCurrentPageNumber() + 1
            local end_xp = doc.getPageXPointer and doc:getPageXPointer(next_page) or nil
            if start_xp and end_xp then
                return doc:getTextFromXPointers(start_xp, end_xp)
            end
            return ""
        end)
        if ok and type(text) == "string" and text ~= "" then
            return text
        end
    end

    -- MuPDF / PDF / DjVu fallback
    if doc.getPageText then
        local ok, text = pcall(function()
            local p = self:getCurrentPageNumber()
            local t = doc:getPageText(p)
            if type(t) == "string" then return t end
            if type(t) == "table" then
                local parts = {}
                for _, block in ipairs(t) do
                    if type(block) == "table" then
                        for _, line in ipairs(block) do
                            if type(line) == "table" and line.word then
                                table.insert(parts, line.word)
                            elseif type(line) == "string" then
                                table.insert(parts, line)
                            end
                        end
                    end
                end
                return table.concat(parts, " ")
            end
            return ""
        end)
        if ok and type(text) == "string" then
            return text
        end
    end

    return ""
end

local function normalize_title(t)
    if not t then return "" end
    return t:lower():gsub("[^%w]+", " "):match("^%s*(.-)%s*$") or ""
end

local function titles_contain_whole_words(a, b)
    if a == "" or b == "" then return false end
    local shorter, longer = a, b
    if #a > #b then
        shorter, longer = b, a
    end
    -- Avoid short/numeric tokens like "1", "2", "ii" matching unrelated titles
    if #shorter < 4 then return false end
    return (" " .. longer .. " "):find(" " .. shorter .. " ", 1, true) ~= nil
end

local function chapter_word_midpoints(chapters)
    local total = 0
    for _, ch in ipairs(chapters) do
        total = total + math.max(0, tonumber(ch.word_count) or 0)
    end
    local midpoints = {}
    if total > 0 then
        local acc = 0
        for i, ch in ipairs(chapters) do
            local wc = math.max(0, tonumber(ch.word_count) or 0)
            midpoints[i] = (acc + wc * 0.5) / total
            acc = acc + wc
        end
    else
        local n = math.max(1, #chapters)
        for i = 1, #chapters do
            midpoints[i] = (i - 0.5) / n
        end
    end
    return midpoints, total
end

local function find_matching_chapters(chapters, norm_target, field)
    if norm_target == "" then return {} end
    local exact = {}
    local fuzzy = {}
    for i, ch in ipairs(chapters) do
        local norm_val = normalize_title(ch[field])
        if norm_val ~= "" then
            if norm_val == norm_target then
                table.insert(exact, { idx = i, ch = ch })
            elseif titles_contain_whole_words(norm_val, norm_target) then
                table.insert(fuzzy, { idx = i, ch = ch })
            end
        end
    end
    if #exact > 0 then return exact end
    return fuzzy
end

local function filter_by_part_ancestors(candidates, norm_ancestors)
    if #norm_ancestors == 0 then return {} end
    local exact = {}
    local fuzzy = {}
    for _, cand in ipairs(candidates) do
        local norm_part = normalize_title(cand.ch.part_title)
        if norm_part ~= "" then
            local matched_exact = false
            local matched_fuzzy = false
            for _, anc in ipairs(norm_ancestors) do
                if anc ~= "" then
                    if norm_part == anc then
                        matched_exact = true
                        break
                    elseif titles_contain_whole_words(norm_part, anc) then
                        matched_fuzzy = true
                    end
                end
            end
            if matched_exact then
                table.insert(exact, cand)
            elseif matched_fuzzy then
                table.insert(fuzzy, cand)
            end
        end
    end
    if #exact > 0 then return exact end
    return fuzzy
end

function StorySoFar:getCurrentTocPath(pageno)
    local toc = self.ui and self.ui.toc
    if not toc then return {} end

    -- Prefer XPointer on CREngine (EPUB/MOBI/FB2) for mid-page chapter accuracy,
    -- falling back to numeric page number.
    local pos = pageno
    if self.ui.document and self.ui.document.getXPointer then
        local ok, xp = pcall(function() return self.ui.document:getXPointer() end)
        if ok and type(xp) == "string" and xp ~= "" then
            pos = xp
        end
    end

    local function query_path(target)
        if toc.getFullTocTitleByPage then
            local ok, list = pcall(function() return toc:getFullTocTitleByPage(target) end)
            if ok and type(list) == "table" and #list > 0 then
                return list
            end
        end
        if toc.getTocTitleByPage then
            local ok, t = pcall(function() return toc:getTocTitleByPage(target) end)
            if ok and type(t) == "string" and t ~= "" then
                return { t }
            end
        end
        return {}
    end

    local path = query_path(pos)
    if #path == 0 and pos ~= pageno then
        path = query_path(pageno)
    end
    return path
end

function StorySoFar:detectCurrentChapterIndex(store)
    local chapters = store:getStoryChapters()
    if #chapters == 0 then return 0 end

    local pageno = self:getCurrentPageNumber()
    local total_pages = 1
    if self.ui and self.ui.document and self.ui.document.getPageCount then
        local ok, cnt = pcall(function() return self.ui.document:getPageCount() end)
        if ok and type(cnt) == "number" and cnt >= 1 then
            total_pages = cnt
        end
    end
    local ratio = math.max(0, math.min(1, (pageno - 1) / math.max(1, total_pages)))
    local midpoints, total_words = chapter_word_midpoints(chapters)

    local function pick_best_candidate(candidates, norm_ancestors)
        if #candidates == 0 then return nil end
        if #candidates == 1 then return candidates[1].ch end

        local by_part = filter_by_part_ancestors(candidates, norm_ancestors)
        if #by_part == 1 then return by_part[1].ch end
        local pool = (#by_part > 0) and by_part or candidates

        local best = pool[1]
        local best_dist = math.abs((midpoints[best.idx] or 0) - ratio)
        for i = 2, #pool do
            local cand = pool[i]
            local dist = math.abs((midpoints[cand.idx] or 0) - ratio)
            if dist < best_dist then
                best = cand
                best_dist = dist
            end
        end
        return best.ch
    end

    local toc_path = self:getCurrentTocPath(pageno)
    if #toc_path > 0 then
        -- 1. Try matching from innermost to outermost TOC title against chapter.title
        for i = #toc_path, 1, -1 do
            local norm_toc = normalize_title(toc_path[i])
            local candidates = find_matching_chapters(chapters, norm_toc, "title")
            if #candidates > 0 then
                local norm_ancestors = {}
                for j = 1, i - 1 do
                    table.insert(norm_ancestors, normalize_title(toc_path[j]))
                end
                local matched = pick_best_candidate(candidates, norm_ancestors)
                if matched then
                    -- Strictly no spoilers: if reading Chapter N, cap at Chapter N - 1
                    return math.max(0, matched.story_index - 1)
                end
            end
        end

        -- 2. If user is on a Part divider page (or TOC only lists parts),
        --    match against chapter.part_title and disambiguate by reading progress.
        for i = #toc_path, 1, -1 do
            local norm_toc = normalize_title(toc_path[i])
            local candidates = find_matching_chapters(chapters, norm_toc, "part_title")
            if #candidates > 0 then
                local matched = pick_best_candidate(candidates, {})
                if matched then
                    return math.max(0, matched.story_index - 1)
                end
            end
        end
    end

    -- Fallback: proportional reading position (word-count weighted when available)
    if total_words > 0 then
        local target_words = ratio * total_words
        local acc = 0
        for _, ch in ipairs(chapters) do
            acc = acc + math.max(0, tonumber(ch.word_count) or 0)
            if acc >= target_words then
                return math.max(0, ch.story_index - 1)
            end
        end
        return chapters[#chapters].story_index
    end

    return math.floor(ratio * #chapters)
end

function StorySoFar:getSpoilerChapter(store)
    local override = self.ui.doc_settings and self.ui.doc_settings:readSetting("storysofar_chapter_override")
    if override ~= nil then
        return math.max(0, tonumber(override) or 0)
    end
    return self:detectCurrentChapterIndex(store)
end

function StorySoFar:adjustSpoilerChapter(delta)
    local store = self:openStore()
    if not store then return end
    local current = self:getSpoilerChapter(store)
    local max_gen = store:getLatestGeneratedChapter()
    store:close()
    local next_ch = math.max(0, math.min(max_gen, current + delta))
    self.ui.doc_settings:saveSetting("storysofar_chapter_override", next_ch)
end

-- ---------------------------------------------------------------------------
-- Instant Highlight-to-Lookup Hook
-- ---------------------------------------------------------------------------

function StorySoFar:_findLookupMatches(word)
    if not self:hasLocalSidecar() or not word or word == "" then
        return {}
    end
    local store = self:openStore()
    if not store then return {} end
    local max_ch = self:getSpoilerChapter(store)
    local matches = store:matchHighlightText(word, max_ch)
    store:close()
    return matches
end

function StorySoFar:_buildLookupButtonSpec(word, close_fn)
    local matches = self:_findLookupMatches(word)
    if #matches == 0 then
        return nil
    end

    if #matches == 1 then
        local ent = matches[1]
        return {
            id = "storysofar_lookup",
            text = string.format(_("StorySoFar: %s"), ent.canonical_name),
            callback = function()
                if close_fn then close_fn() end
                UI.showEntityDetail(self, ent.entity_id)
            end,
        }
    end

    return {
        id = "storysofar_lookup",
        text = string.format(_("StorySoFar (%d matches)"), #matches),
        callback = function()
            if close_fn then close_fn() end
            UI.showMatchChooser(self, matches, string.format(_("Matches for \"%s\""), word or ""))
        end,
    }
end

function StorySoFar:registerHighlightHook()
    if not self.ui or not self.ui.highlight or not self.ui.highlight.addToHighlightDialog then
        return
    end
    self.ui.highlight:addToHighlightDialog("09_storysofar", function(this)
        local selected = this.selected_text and this.selected_text.text or ""
        local spec = self:_buildLookupButtonSpec(selected, function() this:onClose() end)
        if not spec then
            return {
                text = "",
                show_in_highlight_dialog_func = function() return false end,
            }
        end
        spec.show_in_highlight_dialog_func = function() return true end
        return spec
    end)
end

function StorySoFar:registerDictionaryHook()
    -- Single-word long-press opens DictQuickLookup (the dictionary popup).
    -- Only show the StorySoFar button when the word matches a known character/object.
    if self.ui and self.ui.dictionary and self.ui.dictionary.addToDictButtons then
        self.ui.dictionary:addToDictButtons({
            id = "storysofar_dict_lookup",
            text = _("StorySoFar"),
            menu_text = _("StorySoFar"),
            insert_first = true,
            show_func = function(dict_popup)
                local word = dict_popup and dict_popup.word or ""
                return #self:_findLookupMatches(word) > 0
            end,
            callback = function(dict_popup)
                local word = dict_popup and dict_popup.word or ""
                local spec = self:_buildLookupButtonSpec(word, function()
                    if dict_popup and dict_popup.onClose then dict_popup:onClose() end
                end)
                if spec then spec.callback() end
            end,
        })
        return
    end

    if _dict_hook_installed then return end
    _dict_hook_installed = true

    local orig_init = DictQuickLookup.init
    DictQuickLookup.init = function(dict_self)
        local orig_tweak = dict_self.tweak_buttons_func
        dict_self.tweak_buttons_func = function(obj, buttons)
            if orig_tweak then
                orig_tweak(obj, buttons)
            end
            local plugin = _active_plugin
            if not plugin then return end
            local word = (obj and obj.word) or (dict_self and dict_self.word) or ""
            local spec = plugin:_buildLookupButtonSpec(word, function()
                if obj and obj.onClose then
                    obj:onClose()
                elseif dict_self and dict_self.onClose then
                    dict_self:onClose()
                end
            end)
            if spec then
                table.insert(buttons, 1, { spec })
            end
        end
        orig_init(dict_self)
    end
end

-- ---------------------------------------------------------------------------
-- Server Auto-Match & Sync
-- ---------------------------------------------------------------------------

function StorySoFar:collectBookIdentity()
    local props = self.ui.doc_props or {}
    local file = self.ui.document and self.ui.document.file or ""
    local filename = file:match("([^/\\]+)$") or file
    local partial_md5 = nil
    if file ~= "" and util.partialMD5 then
        local ok, h = pcall(util.partialMD5, file)
        if ok then partial_md5 = h end
    end

    local identifiers = props.identifiers or ""
    local isbn = identifiers:match("97[89][%d%-]+") or identifiers:match("isbn:([^%s,;]+)")
    local asin = identifiers:match("B0[0-9A-Z]{8}") or identifiers:match("asin:([^%s,;]+)")

    return {
        partial_md5 = partial_md5,
        title = props.title or "",
        author = props.authors or "",
        isbn = isbn,
        asin = asin,
        filename = filename,
    }
end

function StorySoFar:promptSyncIfMissing()
    local dlg
    dlg = ButtonDialog:new{
        title = _("No StorySoFar recap cached for this book yet."),
        buttons = {
            {
                {
                    text = _("Download from StorySoFar Server"),
                    callback = function()
                        UIManager:close(dlg)
                        self:syncCurrentBook()
                    end,
                },
            },
            {
                {
                    text = _("Configure Server URL"),
                    callback = function()
                        UIManager:close(dlg)
                        self:showServerUrlDialog()
                    end,
                },
            },
        },
    }
    UIManager:show(dlg)
end

function StorySoFar:downloadBookById(book_id, book_title, quiet)
    local dest = self:getSidecarPath()
    if not dest then
        if not quiet then
            UIManager:show(InfoMessage:new{ text = _("Cannot locate book .sdr folder.") })
        end
        return
    end
    local etag = self.ui.doc_settings:readSetting("storysofar_etag")
    local status, res = Sync.downloadSidecar(self:getServerUrl(), self:getApiToken(), book_id, dest, etag)
    if not status then
        if quiet then
            logger.warn("StorySoFar: background sidecar download failed:", res)
        else
            UIManager:show(InfoMessage:new{ text = _("Sync failed: ") .. tostring(res) })
        end
        return
    end
    self.ui.doc_settings:saveSetting("storysofar_book_id", book_id)
    if res then
        self.ui.doc_settings:saveSetting("storysofar_etag", res)
    end
    if status == "not_modified" then
        if not quiet then
            UIManager:show(InfoMessage:new{
                text = string.format(_("StorySoFar is already up to date for \"%s\"."), book_title or "this book"),
                timeout = 2,
            })
        end
    else
        UIManager:show(InfoMessage:new{
            text = string.format(_("Synced \"%s\" for offline reading!"), book_title or "this book"),
            timeout = 2,
        })
    end
end

function StorySoFar:uploadCurrentBook(opts)
    opts = opts or {}
    local quiet = opts.quiet == true
    local file = self.ui and self.ui.document and self.ui.document.file or ""
    if not self:isUploadableBookFile(file) then
        if not quiet then
            UIManager:show(InfoMessage:new{
                text = _("Unsupported file format. StorySoFar only supports .epub, .kfx, and .kfx-zip books."),
                timeout = 4,
            })
        end
        return false
    end

    local up_res, up_err = Sync.uploadBook(self:getServerUrl(), self:getApiToken(), file)
    if not up_res or not up_res.book then
        logger.warn("StorySoFar: book upload failed:", up_err)
        if not quiet then
            UIManager:show(InfoMessage:new{
                text = _("Upload failed: ") .. tostring(up_err),
                timeout = 4,
            })
        end
        return false
    end

    local book = up_res.book
    if self.ui and self.ui.doc_settings then
        self.ui.doc_settings:saveSetting("storysofar_book_id", book.id)
    end

    local title = book.title or (self.ui.doc_props and self.ui.doc_props.title) or file:match("([^/\\]+)$") or "book"
    if up_res.already_existed then
        if (book.generated_chapters or 0) > 0 then
            self:downloadBookById(book.id, title, quiet)
        elseif not quiet then
            UIManager:show(InfoMessage:new{
                text = string.format(_("StorySoFar: Linked existing book \"%s\"."), title),
                timeout = 2,
            })
        end
    else
        UIManager:show(InfoMessage:new{
            text = string.format(_("StorySoFar: Uploaded \"%s\" to server."), title),
            timeout = 3,
        })
    end
    return true
end

function StorySoFar:scheduleAutoUpload(delay)
    if not self:isAutoUploadEnabled() then return end
    if not self:hasConfiguredServerUrl() then return end
    if not self.ui or not self.ui.doc_settings or not self.ui.document then return end
    if self.ui.doc_settings:readSetting("storysofar_book_id") then return end
    if self:hasLocalSidecar() then return end
    if not self:isUploadableBookFile(self.ui.document.file) then return end
    if self._auto_upload_attempted then return end

    if self._auto_upload_task then
        UIManager:unschedule(self._auto_upload_task)
    end
    self._auto_upload_task = function()
        self._auto_upload_task = nil
        self:autoUploadIfNew()
    end
    UIManager:scheduleIn(delay or 1.5, self._auto_upload_task)
end

function StorySoFar:autoUploadIfNew()
    if self._auto_upload_attempted then return end
    if not self:isAutoUploadEnabled() or not self:hasConfiguredServerUrl() then return end
    if not self.ui or not self.ui.doc_settings or not self.ui.document then return end
    if self.ui.doc_settings:readSetting("storysofar_book_id") or self:hasLocalSidecar() then return end

    local file = self.ui.document.file
    if not self:isUploadableBookFile(file) then return end

    if not NetworkMgr:isOnline() then
        logger.dbg("StorySoFar: offline, deferring auto-upload until Wi-Fi connects")
        return
    end

    self._auto_upload_attempted = true

    local base_url = self:getServerUrl()
    local token = self:getApiToken()
    local identity = self:collectBookIdentity()

    local res, err = Sync.matchBook(base_url, token, identity)
    if not res then
        logger.warn("StorySoFar: auto-upload match check failed:", err)
        return
    end

    if res.match and (res.confidence == "exact_hash" or res.confidence == "identifier" or res.confidence == "title_author") then
        self.ui.doc_settings:saveSetting("storysofar_book_id", res.match.id)
        if (res.match.generated_chapters or 0) > 0 then
            self:downloadBookById(res.match.id, res.match.title, true)
        end
        return
    end

    logger.info("StorySoFar: new book detected, uploading to server:", file)
    self:uploadCurrentBook({ quiet = true })
end

function StorySoFar:showManualBookPicker(candidates)
    local items = {}
    local file = self.ui and self.ui.document and self.ui.document.file or ""
    if self:isUploadableBookFile(file) then
        table.insert(items, {
            text = _("⬆ Upload This Book to Server"),
            bold = true,
            callback = function()
                UIManager:close(self._picker_menu)
                self:uploadCurrentBook({ quiet = false })
            end,
        })
    end
    for _, b in ipairs(candidates) do
        table.insert(items, {
            text = string.format("%s — %s", b.title, b.author or ""),
            mandatory = string.format("%d/%d ch", b.generated_chapters or 0, b.total_story_chapters or 0),
            callback = function()
                UIManager:close(self._picker_menu)
                self:downloadBookById(b.id, b.title)
            end,
        })
    end
    self._picker_menu = Menu:new{
        title = _("Link Book on StorySoFar Server"),
        item_table = items,
        is_borderless = true,
        is_popout = false,
    }
    UIManager:show(self._picker_menu)
end

function StorySoFar:syncCurrentBook(force_manual_pick)
    NetworkMgr:runWhenOnline(function()
        local base_url = self:getServerUrl()
        local token = self:getApiToken()
        local saved_id = (not force_manual_pick) and self.ui.doc_settings:readSetting("storysofar_book_id") or nil

        if saved_id then
            self:downloadBookById(saved_id)
            return
        end

        if force_manual_pick then
            local data, err = Sync.listBooks(base_url, token)
            if not data then
                UIManager:show(InfoMessage:new{ text = _("Could not reach server: ") .. tostring(err) })
                return
            end
            self:showManualBookPicker(data.books or {})
            return
        end

        local identity = self:collectBookIdentity()
        local res, err = Sync.matchBook(base_url, token, identity)
        if not res then
            UIManager:show(InfoMessage:new{ text = _("Sync error: ") .. tostring(err) })
            return
        end

        if res.match and (res.confidence == "exact_hash" or res.confidence == "identifier" or res.confidence == "title_author") then
            self:downloadBookById(res.match.id, res.match.title)
        elseif res.candidates and #res.candidates > 0 then
            self:showManualBookPicker(res.candidates)
        elseif self:isUploadableBookFile(self.ui.document and self.ui.document.file or "") then
            self:uploadCurrentBook({ quiet = false })
        else
            UIManager:show(InfoMessage:new{
                text = _("No matching book found on StorySoFar server, and this file format cannot be uploaded."),
                timeout = 4,
            })
        end
    end)
end

-- ---------------------------------------------------------------------------
-- Settings Dialogs
-- ---------------------------------------------------------------------------

function StorySoFar:showServerUrlDialog()
    local dlg
    dlg = InputDialog:new{
        title = _("StorySoFar Server URL"),
        input = self:getServerUrl(),
        input_hint = "http://192.168.1.42:8000",
        buttons = {
            {
                {
                    text = _("Cancel"),
                    callback = function() UIManager:close(dlg) end,
                },
                {
                    text = _("Test & Save"),
                    is_enter_default = true,
                    callback = function()
                        local url = dlg:getInputText()
                        UIManager:close(dlg)
                        G_reader_settings:saveSetting("storysofar_server_url", url)
                        NetworkMgr:runWhenOnline(function()
                            local res, err = Sync.ping(url, self:getApiToken())
                            if res then
                                UIManager:show(InfoMessage:new{
                                    text = string.format(_("Connected to StorySoFar v%s!"), res.version or "?"),
                                    timeout = 2,
                                })
                                self._auto_upload_attempted = false
                                self:scheduleAutoUpload(0.5)
                            else
                                UIManager:show(InfoMessage:new{
                                    text = _("Saved, but connection test failed: ") .. tostring(err),
                                    timeout = 4,
                                })
                            end
                        end)
                    end,
                },
            },
        },
    }
    UIManager:show(dlg)
    dlg:onShowKeyboard()
end

-- ---------------------------------------------------------------------------
-- KOReader Main Menu Integration (Tools -> StorySoFar)
-- ---------------------------------------------------------------------------

function StorySoFar:buildOnThisPageSubmenu()
    local store = self:openStore()
    if not store then
        return {
            { text = _("Sync this book first to enable On This Page"), enabled = false },
        }
    end
    local max_ch = self:getSpoilerChapter(store)
    local matches = store:findEntitiesInText(self:getCurrentPageText(), max_ch)
    store:close()

    if #matches == 0 then
        return {
            { text = _("No tracked characters/objects on this page"), enabled = false },
        }
    end

    local items = {}
    for _, ent in ipairs(matches) do
        local sub = (ent.subtype and ent.subtype ~= "") and (" — " .. ent.subtype) or ""
        table.insert(items, {
            text = ent.canonical_name .. sub,
            callback = function()
                UI.showEntityDetail(self, ent.entity_id)
            end,
        })
    end
    return items
end

function StorySoFar:addToMainMenu(menu_items)
    menu_items.storysofar = {
        text = _("StorySoFar"),
        sorting_hint = "tools",
        sub_item_table_func = function()
            local has_cache = self:hasLocalSidecar()
            local ch_label = _("Not synced yet")
            if has_cache then
                local store = self:openStore()
                if store then
                    local ch = self:getSpoilerChapter(store)
                    local is_override = self.ui.doc_settings:readSetting("storysofar_chapter_override") ~= nil
                    ch_label = string.format(
                        _("No spoilers past: Ch %d%s"),
                        ch,
                        is_override and _(" (manual)") or _(" (auto)")
                    )
                    store:close()
                end
            end

            return {
                {
                    text = _("On This Page"),
                    enabled = has_cache,
                    sub_item_table_func = function()
                        return self:buildOnThisPageSubmenu()
                    end,
                },
                {
                    text = _("Story So Far"),
                    callback = function() UI.showStorySoFar(self) end,
                },
                {
                    text = _("Characters & Objects"),
                    callback = function() UI.showEntitiesMenu(self) end,
                },
                {
                    text = _("Chapter Recaps"),
                    callback = function() UI.showChapterRecaps(self) end,
                },
                {
                    text = ch_label,
                    enabled = has_cache,
                    callback = function()
                        self.ui.doc_settings:delSetting("storysofar_chapter_override")
                        UIManager:show(InfoMessage:new{
                            text = _("Reset spoiler boundary to automatic chapter detection."),
                            timeout = 2,
                        })
                    end,
                    separator = true,
                },
                {
                    text = _("Sync with PC Server"),
                    callback = function() self:syncCurrentBook(false) end,
                },
                {
                    text = _("Upload Book to Server"),
                    enabled = self:isUploadableBookFile(self.ui.document and self.ui.document.file or ""),
                    callback = function()
                        NetworkMgr:runWhenOnline(function()
                            self:uploadCurrentBook({ quiet = false })
                        end)
                    end,
                },
                {
                    text = _("Link to Different Book on Server..."),
                    callback = function() self:syncCurrentBook(true) end,
                },
                {
                    text = _("Auto-upload new books"),
                    checked_func = function() return self:isAutoUploadEnabled() end,
                    callback = function()
                        G_reader_settings:saveSetting("storysofar_auto_upload", not self:isAutoUploadEnabled())
                    end,
                },
                {
                    text = _("Server URL..."),
                    callback = function() self:showServerUrlDialog() end,
                },
            }
        end,
    }
end

return StorySoFar
