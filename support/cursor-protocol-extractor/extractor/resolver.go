// resolver.go 解析压缩 bundle 中的局部符号、模块别名和导出别名。
package main

import (
	"regexp"
	"sort"
	"strings"
)

// newTypeResolver 建立消息、枚举和模块别名的统一索引。
func newTypeResolver(messages []Message, enums []Enum, aliases aliasIndex, exportAliases aliasIndex) *TypeResolver {
	resolver := &TypeResolver{
		bySymbol: make(map[string][]symbolDef),
		byAlias:  make(map[string][]symbolDef),
		byShort:  make(map[string][]symbolDef),
	}

	add := func(symbol, typeName string, pos int, moduleStart int, kind string) {
		symbol = strings.TrimSpace(symbol)
		typeName = strings.TrimSpace(typeName)
		if symbol == "" || typeName == "" {
			return
		}
		def := symbolDef{TypeName: typeName, Pos: pos, ModuleStart: moduleStart, Kind: kind}
		resolver.bySymbol[symbol] = append(resolver.bySymbol[symbol], def)
		_, shortName := parseTypeName(typeName)
		if shortName != "" {
			resolver.byShort[shortName] = append(resolver.byShort[shortName], def)
			underscoreAlias := strings.ReplaceAll(shortName, ".", "_")
			if underscoreAlias != shortName {
				resolver.byShort[underscoreAlias] = append(resolver.byShort[underscoreAlias], def)
			}
			if idx := strings.LastIndex(shortName, "."); idx > 0 && idx+1 < len(shortName) {
				resolver.byShort[shortName[idx+1:]] = append(resolver.byShort[shortName[idx+1:]], def)
			}
			if idx := strings.LastIndex(underscoreAlias, "_"); idx > 0 && idx+1 < len(underscoreAlias) {
				resolver.byShort[underscoreAlias[idx+1:]] = append(resolver.byShort[underscoreAlias[idx+1:]], def)
			}
		}
	}
	addAlias := func(symbol, typeName string, pos int, moduleStart int, kind string) {
		symbol = strings.TrimSpace(symbol)
		typeName = strings.TrimSpace(typeName)
		if symbol == "" || typeName == "" {
			return
		}
		resolver.byAlias[symbol] = append(resolver.byAlias[symbol], symbolDef{
			TypeName: typeName, Pos: pos, ModuleStart: moduleStart, Kind: kind,
		})
	}

	for _, msg := range messages {
		add(msg.VarName, msg.TypeName, msg.Pos, msg.ModuleStart, "message")
		if msg.InternalName != "" && msg.InternalName != msg.VarName {
			add(msg.InternalName, msg.TypeName, msg.Pos, msg.ModuleStart, "message")
		}
		for _, alias := range aliasesForSymbols(aliases[msg.ModuleStart], msg.VarName, msg.InternalName) {
			addAlias(alias, msg.TypeName, msg.Pos, msg.ModuleStart, "message")
		}
	}
	for _, enum := range enums {
		add(enum.VarName, enum.TypeName, enum.Pos, enum.ModuleStart, "enum")
		for _, alias := range aliasesForSymbols(aliases[enum.ModuleStart], enum.VarName) {
			addAlias(alias, enum.TypeName, enum.Pos, enum.ModuleStart, "enum")
		}
	}

	for _, msg := range messages {
		for _, alias := range aliasesForSymbols(exportAliases[msg.ModuleStart], msg.VarName, msg.InternalName) {
			addAlias(alias, msg.TypeName, msg.Pos, msg.ModuleStart, "message")
		}
	}
	for _, enum := range enums {
		for _, alias := range aliasesForSymbols(exportAliases[enum.ModuleStart], enum.VarName) {
			addAlias(alias, enum.TypeName, enum.Pos, enum.ModuleStart, "enum")
		}
	}

	return resolver
}

// buildAliasIndex 提取变量声明和赋值形成的局部别名。
func buildAliasIndex(text string, moduleStarts []int) aliasIndex {
	directByModule := make(map[int]map[string]string)
	addMatches := func(matches [][]int) {
		for _, match := range matches {
			alias := strings.TrimSpace(text[match[2]:match[3]])
			target := strings.TrimSpace(text[match[4]:match[5]])
			if alias == "" || target == "" || alias == target {
				continue
			}
			moduleStart := moduleStartForPos(moduleStarts, match[0])
			if directByModule[moduleStart] == nil {
				directByModule[moduleStart] = make(map[string]string)
			}
			directByModule[moduleStart][alias] = target
		}
	}

	addMatches(varAliasRe.FindAllStringSubmatchIndex(text, -1))
	addMatches(assignmentAliasRe.FindAllStringSubmatchIndex(text, -1))

	resolveRoot := func(direct map[string]string, symbol string) string {
		seen := make(map[string]bool)
		current := symbol
		for {
			if seen[current] {
				return symbol
			}
			seen[current] = true
			next := direct[current]
			if next == "" {
				return current
			}
			current = next
		}
	}

	aliasSets := make(map[int]map[string]map[string]bool)
	addAlias := func(moduleStart int, root string, alias string) {
		root = strings.TrimSpace(root)
		alias = strings.TrimSpace(alias)
		if root == "" || alias == "" || root == alias {
			return
		}
		if aliasSets[moduleStart] == nil {
			aliasSets[moduleStart] = make(map[string]map[string]bool)
		}
		if aliasSets[moduleStart][root] == nil {
			aliasSets[moduleStart][root] = make(map[string]bool)
		}
		aliasSets[moduleStart][root][alias] = true
	}

	for moduleStart, direct := range directByModule {
		for alias := range direct {
			root := resolveRoot(direct, alias)
			addAlias(moduleStart, root, alias)
		}
	}

	if len(aliasSets) == 0 {
		return nil
	}
	aliases := make(aliasIndex, len(aliasSets))
	for moduleStart, roots := range aliasSets {
		aliases[moduleStart] = make(map[string][]string, len(roots))
		for root, set := range roots {
			for alias := range set {
				aliases[moduleStart][root] = append(aliases[moduleStart][root], alias)
			}
			sort.Strings(aliases[moduleStart][root])
		}
	}
	return aliases
}

// buildWebpackExportAliasIndex 提取 Webpack 导出表中的符号别名。
func buildWebpackExportAliasIndex(text string, moduleStarts []int) aliasIndex {
	aliasSets := make(map[int]map[string]map[string]bool)
	addAlias := func(moduleStart int, root string, alias string) {
		root = strings.TrimSpace(root)
		alias = strings.TrimSpace(alias)
		if root == "" || alias == "" || root == alias {
			return
		}
		if aliasSets[moduleStart] == nil {
			aliasSets[moduleStart] = make(map[string]map[string]bool)
		}
		if aliasSets[moduleStart][root] == nil {
			aliasSets[moduleStart][root] = make(map[string]bool)
		}
		aliasSets[moduleStart][root][alias] = true
	}

	// Webpack 通过 n.d(t, { KS: () => T }) 暴露成员；服务使用 r.KS，消息定义使用局部符号 T。
	for _, blockMatch := range webpackExportBlockRe.FindAllStringIndex(text, -1) {
		moduleStart := moduleStartForPos(moduleStarts, blockMatch[0])
		blockStart := blockMatch[1] - 1
		blockEnd := findMatchingBrace(text, blockStart)
		if blockEnd == -1 {
			continue
		}
		block := text[blockStart:blockEnd]
		for _, entry := range webpackExportEntryRe.FindAllStringSubmatch(block, -1) {
			addAlias(moduleStart, entry[2], entry[1])
		}
	}

	if len(aliasSets) == 0 {
		return nil
	}
	aliases := make(aliasIndex, len(aliasSets))
	for moduleStart, roots := range aliasSets {
		aliases[moduleStart] = make(map[string][]string, len(roots))
		for root, set := range roots {
			for alias := range set {
				aliases[moduleStart][root] = append(aliases[moduleStart][root], alias)
			}
			sort.Strings(aliases[moduleStart][root])
		}
	}
	return aliases
}

// aliasesForSymbols 返回目标符号集合对应的去重别名。
func aliasesForSymbols(aliases map[string][]string, symbols ...string) []string {
	if len(aliases) == 0 {
		return nil
	}
	seen := make(map[string]bool)
	var result []string
	for _, symbol := range symbols {
		for _, alias := range aliases[strings.TrimSpace(symbol)] {
			if alias == "" || seen[alias] {
				continue
			}
			seen[alias] = true
			result = append(result, alias)
		}
	}
	sort.Strings(result)
	return result
}

// looksLikeFullTypeName 判断引用是否已经是全限定协议类型名。
func looksLikeFullTypeName(ref string) bool {
	trimmed := strings.TrimSpace(ref)
	if strings.HasPrefix(trimmed, "google.protobuf.") || strings.HasPrefix(trimmed, "google.rpc.") {
		return true
	}
	matched, _ := regexp.MatchString(`^[\w.]+\.v\d+\.[\w.]+$`, trimmed)
	return matched
}

// pickBestDefinition 按源码作用域、类别、首选包和源码距离选择定义。
// 模块内同名声明是 JS 词法作用域的最近绑定,必须先于包偏好筛选,
// 否则同包另一模块的同名符号会错误遮蔽当前模块内的正确符号。
// contextModuleStart 为 -1 表示不限定模块作用域。
func pickBestDefinition(candidates []symbolDef, contextPos int, contextModuleStart int, preferredPkg string, expectedKind string) (symbolDef, bool) {
	if len(candidates) == 0 {
		return symbolDef{}, false
	}

	filtered := candidates
	if strings.TrimSpace(expectedKind) != "" {
		tmp := make([]symbolDef, 0, len(candidates))
		for _, item := range candidates {
			if item.Kind == expectedKind {
				tmp = append(tmp, item)
			}
		}
		if len(tmp) > 0 {
			filtered = tmp
		} else if expectedKind == "enum" {
			// 显式 kind:"enum" 字段不能回退到同名消息;保留原始引用,
			// 由调用方/渲染阶段按未解析处理。
			return symbolDef{}, false
		}
	}

	// schema 压缩声明的 #N 引用无法提前区分消息与枚举(如 b_ 既可能是
	// 枚举也可能是消息);类型过滤失败时回退为不按类别匹配。
	if len(filtered) == 0 && expectedKind == "message" {
		enumOnly := make([]symbolDef, 0, len(candidates))
		for _, item := range candidates {
			if item.Kind == "enum" {
				enumOnly = append(enumOnly, item)
			}
		}
		if len(enumOnly) > 0 {
			filtered = enumOnly
		}
	}

	if contextModuleStart >= 0 {
		tmp := make([]symbolDef, 0, len(filtered))
		for _, item := range filtered {
			if item.ModuleStart == contextModuleStart {
				tmp = append(tmp, item)
			}
		}
		if len(tmp) > 0 {
			filtered = tmp
		} else if !singleCoverageTypeName(filtered) {
			// 裸符号在 JS 中按词法作用域绑定;当前模块没有同名声明时,
			// 只有全局唯一类型才能作为证据,不能按源码距离猜一个。
			return symbolDef{}, false
		}
	}

	if strings.TrimSpace(preferredPkg) != "" {
		// 包内引用优先选择同包定义;bundle 内联的 google.protobuf.* 声明(如
		// SourceContext)只应通过显式全名引用,不遮蔽同包消息的短名解析。
		nonGoogle := make([]symbolDef, 0, len(filtered))
		for _, item := range filtered {
			if !isGooglePkg(pkgOf(item.TypeName)) {
				nonGoogle = append(nonGoogle, item)
			}
		}
		if len(nonGoogle) > 0 {
			filtered = nonGoogle
		}
		tmp := make([]symbolDef, 0, len(filtered))
		for _, item := range filtered {
			pkg, _ := parseTypeName(item.TypeName)
			if pkg == preferredPkg {
				tmp = append(tmp, item)
			}
		}
		if len(tmp) > 0 {
			filtered = tmp
		}
	}

	// 同一短名仍指向多个类型时没有可证明的唯一绑定,直接失败;
	// 同一类型名的多处声明是重复,任取一个。
	if !singleCoverageTypeName(filtered) {
		return symbolDef{}, false
	}
	return filtered[0], true
}

// ResolveTypeName 把局部变量、别名或短名称解析为全限定类型名。
func (resolver *TypeResolver) ResolveTypeName(ref string, contextPos int, contextModuleStart int, preferredPkg string, expectedKind string) (string, bool) {
	definition, ok := resolver.ResolveType(ref, contextPos, contextModuleStart, preferredPkg, expectedKind)
	if !ok {
		return "", false
	}
	return definition.TypeName, true
}

// ResolveType 返回解析到的完整符号定义,调用方可读取 TypeName 与 Kind。
func (resolver *TypeResolver) ResolveType(ref string, contextPos int, contextModuleStart int, preferredPkg string, expectedKind string) (symbolDef, bool) {
	if resolver == nil {
		return symbolDef{}, false
	}

	trimmed := strings.TrimSpace(ref)
	if trimmed == "" {
		return symbolDef{}, false
	}
	if looksLikeFullTypeName(trimmed) {
		return symbolDef{TypeName: trimmed}, true
	}

	resolveBySymbol := func(symbol string, preferSameModule bool) (symbolDef, bool) {
		candidates := resolver.bySymbol[symbol]
		if len(candidates) == 0 {
			return symbolDef{}, false
		}
		moduleStart := -1
		if preferSameModule {
			moduleStart = contextModuleStart
		}
		return pickBestDefinition(candidates, contextPos, moduleStart, preferredPkg, expectedKind)
	}
	resolveByAlias := func(symbol string, targetModuleStart int) (symbolDef, bool) {
		candidates := resolver.byAlias[symbol]
		if len(candidates) == 0 {
			return symbolDef{}, false
		}
		return pickBestDefinition(candidates, contextPos, targetModuleStart, preferredPkg, expectedKind)
	}
	resolveByShort := func(symbol string, preferSameModule bool) (symbolDef, bool) {
		candidates := resolver.byShort[symbol]
		if len(candidates) == 0 {
			return symbolDef{}, false
		}
		moduleStart := -1
		if preferSameModule {
			moduleStart = contextModuleStart
		}
		return pickBestDefinition(candidates, contextPos, moduleStart, preferredPkg, expectedKind)
	}

	if definition, ok := resolveBySymbol(trimmed, !strings.Contains(trimmed, ".")); ok {
		return definition, true
	}
	if definition, ok := resolveByAlias(trimmed, contextModuleStart); ok {
		return definition, true
	}
	if definition, ok := resolveByShort(trimmed, !strings.Contains(trimmed, ".")); ok {
		return definition, true
	}

	if strings.Contains(trimmed, ".") {
		parts := strings.Split(trimmed, ".")
		first := parts[0]
		last := parts[len(parts)-1]
		targetModuleStart := -1
		if imports := resolver.moduleImports[contextModuleStart]; imports != nil {
			targetModuleStart = imports[first]
		}
		if imports := resolver.moduleImportIDs[contextModuleStart]; imports != nil {
			if moduleID := imports[first]; moduleID != "" {
				// 同一 bundle 内的模块编号是确定的:只查该模块的导出/类型变量。
				if resolver.moduleExistsLocally(moduleID) {
					if definition, ok := resolver.resolveLocalModule(moduleID, last, expectedKind); ok {
						return definition, true
					}
					// 模块内找不到导出时,只接受唯一类型的实际 JS 符号/短名,
					// 不能按源码距离猜另一个模块的同名变量。
					if definition, ok := resolveBySymbol(last, false); ok {
						return definition, true
					}
					if definition, ok := resolveByShort(last, false); ok {
						return definition, true
					}
					return resolveGlobalShort(resolver.globalByShort, last, expectedKind)
				}
				// 跨 bundle 导入:使用全局导出索引,但同名导出冲突时必须失败。
				if resolver.globalExports != nil {
					if resolver.globalExports.ambiguous[moduleID][last] ||
						resolver.globalExports.symbolAmbiguous[moduleID][last] {
						return symbolDef{}, false
					}
					if definition, ok := resolver.globalExports.exports[moduleID][last]; ok {
						return definition, true
					}
					if definition, ok := resolver.globalExports.symbols[moduleID][last]; ok {
						return definition, true
					}
				}
				if definition, ok := resolveBySymbol(last, false); ok {
					return definition, true
				}
				if definition, ok := resolveByShort(last, false); ok {
					return definition, true
				}
				return resolveGlobalShort(resolver.globalByShort, last, expectedKind)
			}
		}
		if definition, ok := resolveByAlias(last, targetModuleStart); ok {
			return definition, true
		}
		if definition, ok := resolveBySymbol(last, false); ok {
			return definition, true
		}
		if definition, ok := resolveByShort(last, false); ok {
			return definition, true
		}
		if definition, ok := resolveGlobalShort(resolver.globalByShort, last, expectedKind); ok {
			return definition, true
		}
	}

	if definition, ok := resolveGlobalShort(resolver.globalByShort, trimmed, expectedKind); ok {
		return definition, true
	}

	return symbolDef{}, false
}

// resolveGlobalShort 在所有 bundle 的类型中解析唯一短名。
// 多个不同全限定名意味着无法证明绑定,必须失败而不是按距离选择。
func resolveGlobalShort(index map[string][]symbolDef, name string, expectedKind string) (symbolDef, bool) {
	candidates := index[name]
	if len(candidates) == 0 {
		return symbolDef{}, false
	}
	filtered := candidates
	if expectedKind != "" {
		tmp := make([]symbolDef, 0, len(candidates))
		for _, item := range candidates {
			if item.Kind == expectedKind {
				tmp = append(tmp, item)
			}
		}
		if len(tmp) > 0 {
			filtered = tmp
		}
	}
	if !singleCoverageTypeName(filtered) {
		return symbolDef{}, false
	}
	return filtered[0], true
}

// singleCoverageTypeName 判断候选是否都指向同一个全限定类型名。
func singleCoverageTypeName(definitions []symbolDef) bool {
	if len(definitions) == 0 {
		return false
	}
	first := definitions[0].TypeName
	for _, definition := range definitions[1:] {
		if definition.TypeName != first {
			return false
		}
	}
	return true
}

// moduleExistsLocally 判断模块编号是否属于当前 bundle。
func (resolver *TypeResolver) moduleExistsLocally(moduleID string) bool {
	for _, id := range resolver.localModules {
		if id == moduleID {
			return true
		}
	}
	return false
}

// resolveLocalModule 只在当前 bundle 的指定模块内解析导出或类型变量名。
func (resolver *TypeResolver) resolveLocalModule(moduleID, symbol string, expectedKind string) (symbolDef, bool) {
	if resolver.localExports == nil {
		return symbolDef{}, false
	}
	if resolver.localExports.ambiguous[moduleID][symbol] ||
		resolver.localExports.symbolAmbiguous[moduleID][symbol] {
		return symbolDef{}, false
	}
	if definition, ok := resolver.localExports.exports[moduleID][symbol]; ok {
		return definition, true
	}
	if definition, ok := resolver.localExports.symbols[moduleID][symbol]; ok {
		return definition, true
	}
	return symbolDef{}, false
}

// fallbackTypeToken 从无法解析的引用生成合法类型占位名。
func fallbackTypeToken(ref string) string {
	token := strings.TrimSpace(ref)
	if token == "" {
		return token
	}
	if strings.Contains(token, ".") {
		parts := strings.Split(token, ".")
		return parts[len(parts)-1]
	}
	return token
}

// pkgOf 返回全限定类型名的包部分。
func pkgOf(typeName string) string {
	pkg, _ := parseTypeName(typeName)
	return pkg
}
