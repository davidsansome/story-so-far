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
    self.ui.menu:registerToMainMenu(self)
    self:registerDispatcherActions()
    self:registerHighlightHook()
    self:registerDictionaryHook()
end

function StorySoFar:onCloseDocument()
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

function StorySoFar:getCurrentPageText()
    if not self.ui or not self.ui.document then return "" end
    local doc = self.ui.document

    -- CREngine (EPUB / FB2 / MOBI)
    if doc.getTextFromXPointers and self.ui.view and self.ui.view.state then
        local ok, text = pcall(function()
            local start_xp = doc:getXPointer()
            local next_page = (self.ui.view.state.page or 1) + 1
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
    if doc.getPageText and self.ui.view and self.ui.view.state then
        local ok, text = pcall(function()
            local p = self.ui.view.state.page or 1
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

function StorySoFar:detectCurrentChapterIndex(store)
    local chapters = store:getStoryChapters()
    if #chapters == 0 then return 0 end

    local pageno = self.ui.view and self.ui.view.state and self.ui.view.state.page or 1
    local toc_title = nil
    if self.ui.toc and self.ui.toc.getTocTitleByPage then
        local ok, t = pcall(function() return self.ui.toc:getTocTitleByPage(pageno) end)
        if ok and t and t ~= "" then
            toc_title = t
        end
    end

    if toc_title then
        local norm_toc = normalize_title(toc_title)
        for _, ch in ipairs(chapters) do
            local norm_ch = normalize_title(ch.title)
            if norm_ch ~= "" and (norm_ch == norm_toc or norm_ch:find(norm_toc, 1, true) or norm_toc:find(norm_ch, 1, true)) then
                -- Strictly no spoilers: if reading Chapter N, cap at Chapter N - 1
                return math.max(0, ch.story_index - 1)
            end
        end
    end

    -- Fallback: proportional page estimate capped conservatively
    local total_pages = self.ui.document and self.ui.document:getPageCount() or 1
    local ratio = math.max(0, math.min(1, (pageno - 1) / math.max(1, total_pages)))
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

function StorySoFar:downloadBookById(book_id, book_title)
    local dest = self:getSidecarPath()
    if not dest then
        UIManager:show(InfoMessage:new{ text = _("Cannot locate book .sdr folder.") })
        return
    end
    local etag = self.ui.doc_settings:readSetting("storysofar_etag")
    local status, res = Sync.downloadSidecar(self:getServerUrl(), self:getApiToken(), book_id, dest, etag)
    if not status then
        UIManager:show(InfoMessage:new{ text = _("Sync failed: ") .. tostring(res) })
        return
    end
    self.ui.doc_settings:saveSetting("storysofar_book_id", book_id)
    if res then
        self.ui.doc_settings:saveSetting("storysofar_etag", res)
    end
    if status == "not_modified" then
        UIManager:show(InfoMessage:new{
            text = string.format(_("StorySoFar is already up to date for \"%s\"."), book_title or "this book"),
            timeout = 2,
        })
    else
        UIManager:show(InfoMessage:new{
            text = string.format(_("Synced \"%s\" for offline reading!"), book_title or "this book"),
            timeout = 2,
        })
    end
end

function StorySoFar:showManualBookPicker(candidates)
    local items = {}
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
        else
            UIManager:show(InfoMessage:new{
                text = _("No matching book found on StorySoFar server. Upload it on your PC first."),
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
                    text = _("Link to Different Book on Server..."),
                    callback = function() self:syncCurrentBook(true) end,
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
