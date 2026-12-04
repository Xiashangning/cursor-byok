// modules.go 扫描模块边界、合并声明并执行提取结果校验。
package main

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strings"

	"github.com/jhump/protoreflect/desc"
	"github.com/jhump/protoreflect/desc/protoparse"
)

// moduleStartRe 匹配 Webpack 数字模块的两种起点:3.22 的箭头/函数属性,
// 以及 3.27 的对象方法简写 `8055(t){...}`。
var moduleStartRe = regexp.MustCompile(`(?:^|[,{])\s*(\d+)\s*:\s*(?:function\s*\(\s*[\w$,\s]*\s*\)|\(\s*[\w$,\s]*\s*\)\s*=>)\s*\{|(?:^|[,{])\s*(\d+)\s*\(\s*[\w$,\s]*\s*\)\s*\{`)

// webpackModuleID 从两个可选分组中取模块编号。
func webpackModuleID(text string, match []int) string {
	if match[2] >= 0 {
		return text[match[2]:match[3]]
	}
	if match[4] >= 0 {
		return text[match[4]:match[5]]
	}
	return ""
}

// esmModuleStartRe 匹配 esbuild 的 __esm/__commonJS 模块包装(Cursor 3.27+)。
var esmModuleStartRe = regexp.MustCompile(`__esm\(\{\s*(?:"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')\s*\(\)\s*\{|__commonJS\(\{\s*(?:"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')\s*\(`)

// esmAliasModuleStartRe 匹配同一 __esm 辅助函数的压缩别名,例如 workbench 的
// `W({"file.js"(){...}})`;包装函数名随 bundle 压缩而不同。
var esmAliasModuleStartRe = regexp.MustCompile(`\b[\w$]+\(\{\s*(?:"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')\s*\(\)\s*\{`)

// buildModuleStarts 收集 bundle 内全部模块起始位置。
func buildModuleStarts(text string) []int {
	matches := moduleStartRe.FindAllStringSubmatchIndex(text, -1)
	starts := make([]int, 0, len(matches))
	for _, match := range matches {
		starts = append(starts, match[0])
	}
	for _, match := range esmModuleStartRe.FindAllStringIndex(text, -1) {
		starts = append(starts, match[0])
	}
	for _, match := range esmAliasModuleStartRe.FindAllStringIndex(text, -1) {
		starts = append(starts, match[0])
	}
	sort.Ints(starts)
	return starts
}

// stripJSLineContinuations 移除 JS 字符串里的反斜杠换行续行。3.27 的 esbuild
// 产物会把长标识符和包前缀折行成 `n\\\name`,不先归一化会让类型名/包名带换行。
func stripJSLineContinuations(text string) string {
	if !strings.Contains(text, "\\\n") && !strings.Contains(text, "\\\r") {
		return text
	}
	var b strings.Builder
	b.Grow(len(text))
	for i := 0; i < len(text); i++ {
		if text[i] == '\\' && i+1 < len(text) {
			if text[i+1] == '\n' {
				i++
				continue
			}
			if text[i+1] == '\r' {
				i++
				if i+1 < len(text) && text[i+1] == '\n' {
					i++
				}
				continue
			}
		}
		b.WriteByte(text[i])
	}
	return b.String()
}

// moduleEndForPos 返回指定位置所属模块之后的起点;超出末尾时返回文本长度。
func moduleEndForPos(moduleStarts []int, pos int, size int) int {
	for _, start := range moduleStarts {
		if start > pos {
			return start
		}
	}
	return size
}

// moduleStartForPos 查找指定源码位置所属的模块起点。
func moduleStartForPos(moduleStarts []int, pos int) int {
	if len(moduleStarts) == 0 {
		return 0
	}
	index := sort.Search(len(moduleStarts), func(i int) bool {
		return moduleStarts[i] > pos
	}) - 1
	if index < 0 {
		return 0
	}
	return moduleStarts[index]
}

// buildModuleImportIndex 建立模块局部变量到导入模块编号的映射。
func buildModuleImportIndex(text string, moduleStarts []int) map[int]map[string]int {
	if len(moduleStarts) == 0 {
		return nil
	}

	moduleMatches := moduleStartRe.FindAllStringSubmatchIndex(text, -1)
	moduleStartByID := make(map[string]int, len(moduleMatches))
	for _, match := range moduleMatches {
		moduleStartByID[webpackModuleID(text, match)] = match[0]
	}

	importsByModule := make(map[int]map[string]int)
	for index, moduleStart := range moduleStarts {
		moduleEnd := len(text)
		if index+1 < len(moduleStarts) {
			moduleEnd = moduleStarts[index+1]
		}
		body := text[moduleStart:moduleEnd]
		for _, match := range moduleImportMatches(body) {
			targetModuleStart, ok := moduleStartByID[match[1]]
			if !ok {
				continue
			}
			if importsByModule[moduleStart] == nil {
				importsByModule[moduleStart] = make(map[string]int)
			}
			importsByModule[moduleStart][match[0]] = targetModuleStart
		}
	}
	return importsByModule
}

// buildModuleImportIDIndex 建立模块局部变量到模块编号的映射,用于跨 bundle 解析。
func buildModuleImportIDIndex(text string, moduleStarts []int) map[int]map[string]string {
	if len(moduleStarts) == 0 {
		return nil
	}
	importsByModule := make(map[int]map[string]string)
	for index, moduleStart := range moduleStarts {
		moduleEnd := len(text)
		if index+1 < len(moduleStarts) {
			moduleEnd = moduleStarts[index+1]
		}
		body := text[moduleStart:moduleEnd]
		for _, match := range moduleImportMatches(body) {
			if importsByModule[moduleStart] == nil {
				importsByModule[moduleStart] = make(map[string]string)
			}
			importsByModule[moduleStart][match[0]] = match[1]
		}
	}
	return importsByModule
}

// moduleImportMatches 返回局部变量到模块编号的导入;moduleSequenceImportRe
// 覆盖 `a=(r(1),r(2))` 这类只取最后一个命名空间的压缩写法。
func moduleImportMatches(body string) [][2]string {
	var matches [][2]string
	for _, match := range moduleImportRe.FindAllStringSubmatch(body, -1) {
		matches = append(matches, [2]string{match[1], match[2]})
	}
	for _, match := range moduleSequenceImportRe.FindAllStringSubmatch(body, -1) {
		matches = append(matches, [2]string{match[1], match[2]})
	}
	return matches
}

// buildModuleIDByStart 建立模块起点到 Webpack 模块编号的映射。
func buildModuleIDByStart(text string, moduleStarts []int) map[int]string {
	ids := make(map[int]string, len(moduleStarts))
	for _, match := range moduleStartRe.FindAllStringSubmatchIndex(text, -1) {
		ids[match[0]] = webpackModuleID(text, match)
	}
	return ids
}

// bundleExtraction 保存单个 bundle 的提取中间结果,便于先建立全局模块索引再规范化。
type bundleExtraction struct {
	text          string
	moduleStarts  []int
	moduleIDs     map[int]string
	messages      []Message
	enums         []Enum
	aliases       aliasIndex
	exportAliases aliasIndex
	ledgerStart   int
	moduleIndex   *moduleExportIndex
	declared      int
	matched       int
	missing       []string
	schemaCount   int
	qtCount       int
}

// buildGlobalModuleIndex 从所有 bundle 的模块导出表和已提取类型建立跨 bundle 导出索引。
func buildGlobalModuleIndex(bundles []*bundleExtraction) *moduleExportIndex {
	index := &moduleExportIndex{
		exports:         make(map[string]map[string]symbolDef),
		ambiguous:       make(map[string]map[string]bool),
		symbols:         make(map[string]map[string]symbolDef),
		symbolAmbiguous: make(map[string]map[string]bool),
	}
	for _, bundle := range bundles {
		typesByModule := make(map[string]map[string]symbolDef)
		addType := func(moduleID, symbol string, definition symbolDef) {
			if moduleID == "" || symbol == "" {
				return
			}
			if typesByModule[moduleID] == nil {
				typesByModule[moduleID] = make(map[string]symbolDef)
			}
			typesByModule[moduleID][symbol] = definition
			addModuleSymbol(index, moduleID, symbol, definition)
		}
		for _, message := range bundle.messages {
			moduleID := bundle.moduleIDs[message.ModuleStart]
			definition := symbolDef{TypeName: message.TypeName, Pos: message.Pos, ModuleStart: message.ModuleStart, Kind: "message"}
			addType(moduleID, message.VarName, definition)
			addType(moduleID, message.InternalName, definition)
		}
		for _, enum := range bundle.enums {
			moduleID := bundle.moduleIDs[enum.ModuleStart]
			addType(moduleID, enum.VarName, symbolDef{TypeName: enum.TypeName, Pos: enum.Pos, ModuleStart: enum.ModuleStart, Kind: "enum"})
		}

		for moduleIndex, moduleStart := range bundle.moduleStarts {
			moduleID := bundle.moduleIDs[moduleStart]
			if moduleID == "" {
				continue
			}
			moduleEnd := len(bundle.text)
			if moduleIndex+1 < len(bundle.moduleStarts) {
				moduleEnd = bundle.moduleStarts[moduleIndex+1]
			}
			body := bundle.text[moduleStart:moduleEnd]
			for _, entry := range cjsExportRe.FindAllStringSubmatch(body, -1) {
				if definition, ok := typesByModule[moduleID][entry[2]]; ok {
					addModuleExport(index, moduleID, entry[1], definition)
				}
			}
			for _, block := range moduleExportBlockRe.FindAllStringIndex(body, -1) {
				blockStart := block[1] - 1
				blockEnd := findMatchingBrace(body, blockStart)
				if blockEnd == -1 {
					continue
				}
				for _, entry := range webpackExportEntryRe.FindAllStringSubmatch(body[blockStart:blockEnd], -1) {
					exportName := entry[1]
					localVar := entry[2]
					definition, ok := typesByModule[moduleID][localVar]
					if !ok {
						continue
					}
					addModuleExport(index, moduleID, exportName, definition)
				}
			}
		}
	}
	return index
}

// buildGlobalShortIndex 汇总所有 bundle 的短名类型索引,只用于
// bundle 内无法证明的导入表达式回退;候选类型名必须唯一。
func buildGlobalShortIndex(bundles []*bundleExtraction) map[string][]symbolDef {
	index := make(map[string][]symbolDef)
	add := func(typeName string, pos, moduleStart int, kind string) {
		_, shortName := parseTypeName(typeName)
		if shortName == "" {
			return
		}
		index[shortName] = append(index[shortName], symbolDef{TypeName: typeName, Pos: pos, ModuleStart: moduleStart, Kind: kind})
	}
	for _, bundle := range bundles {
		for _, message := range bundle.messages {
			add(message.TypeName, message.Pos, message.ModuleStart, "message")
		}
		for _, enum := range bundle.enums {
			add(enum.TypeName, enum.Pos, enum.ModuleStart, "enum")
		}
	}
	return index
}

// addModuleSymbol 记录模块内的类型变量名;同名变量指向不同类型时标记 ambiguous。
// 它用于解析 `a.Km` 这类命名空间引用,不依赖导出表是否完整。
func addModuleSymbol(index *moduleExportIndex, moduleID, symbol string, definition symbolDef) {
	if index.symbols[moduleID] == nil {
		index.symbols[moduleID] = make(map[string]symbolDef)
	}
	if index.symbolAmbiguous[moduleID] == nil {
		index.symbolAmbiguous[moduleID] = make(map[string]bool)
	}
	if index.symbolAmbiguous[moduleID][symbol] {
		return
	}
	existing, exists := index.symbols[moduleID][symbol]
	if exists && existing.TypeName != definition.TypeName {
		index.symbolAmbiguous[moduleID][symbol] = true
		delete(index.symbols[moduleID], symbol)
		return
	}
	index.symbols[moduleID][symbol] = definition
}

// addModuleExport 记录模块导出;同名导出指向不同类型时标记 ambiguous 并停止解析。
func addModuleExport(index *moduleExportIndex, moduleID, exportName string, definition symbolDef) {
	if index.exports[moduleID] == nil {
		index.exports[moduleID] = make(map[string]symbolDef)
	}
	if index.ambiguous[moduleID] == nil {
		index.ambiguous[moduleID] = make(map[string]bool)
	}
	if index.ambiguous[moduleID][exportName] {
		return
	}
	existing, exists := index.exports[moduleID][exportName]
	if exists && existing.TypeName != definition.TypeName {
		index.ambiguous[moduleID][exportName] = true
		delete(index.exports[moduleID], exportName)
		return
	}
	index.exports[moduleID][exportName] = definition
}

// activeModuleStarts 指向当前提取 bundle 的模块起点表,供 schema 类声明解析使用。
var activeModuleStarts []int

// ExtractProtosFromFiles 分别提取各 bundle，规范化类型引用后按全限定名合并。
// 多个 bundle 出现同名声明时优先保留靠前输入。
func ExtractProtosFromFiles(inputFiles []string, outputDir string) error {
	activeDiagnostics = newExtractionDiagnostics()
	activeCoverageDeclarations = nil
	defer func() {
		activeDiagnostics = nil
		activeModuleStarts = nil
		activeBasePrefixCache = make(map[string]string)
		activeCoverageDeclarations = nil
	}()

	var bundles []*bundleExtraction
	for _, inputFile := range inputFiles {
		content, err := os.ReadFile(inputFile)
		if err != nil {
			return fmt.Errorf("read %s: %w", inputFile, err)
		}

		text := stripJSLineContinuations(string(content))
		moduleStarts := buildModuleStarts(text)
		activeModuleStarts = moduleStarts
		aliases := buildAliasIndex(text, moduleStarts)
		exportAliases := buildWebpackExportAliasIndex(text, moduleStarts)

		bundleLedgerStart := len(activeCoverageDeclarations)
		messages := extractMessages(text, moduleStarts)
		enums := extractEnums(text, moduleStarts)
		declared, extracted, missing, schemaCount, qtCount := declarationCoverage(
			text,
			activeCoverageDeclarations[bundleLedgerStart:],
			messages,
			enums,
		)
		bundles = append(bundles, &bundleExtraction{
			text:          text,
			moduleStarts:  moduleStarts,
			moduleIDs:     buildModuleIDByStart(text, moduleStarts),
			messages:      messages,
			enums:         enums,
			aliases:       aliases,
			exportAliases: exportAliases,
			ledgerStart:   bundleLedgerStart,
			declared:      declared,
			matched:       extracted,
			missing:       missing,
			schemaCount:   schemaCount,
			qtCount:       qtCount,
		})
	}

	globalExports := buildGlobalModuleIndex(bundles)
	for _, bundle := range bundles {
		// 模块编号只在单个 bundle 内有意义;同名编号跨 bundle 可能指向不同模块。
		bundle.moduleIndex = buildGlobalModuleIndex([]*bundleExtraction{bundle})
	}
	globalTypes := buildGlobalShortIndex(bundles)
	var allMessages []Message
	var allEnums []Enum
	for _, bundle := range bundles {
		activeModuleStarts = bundle.moduleStarts
		resolver := newTypeResolver(bundle.messages, bundle.enums, bundle.aliases, bundle.exportAliases)
		resolver.moduleImports = buildModuleImportIndex(bundle.text, bundle.moduleStarts)
		resolver.moduleImportIDs = buildModuleImportIDIndex(bundle.text, bundle.moduleStarts)
		resolver.globalExports = globalExports
		resolver.localExports = bundle.moduleIndex
		resolver.localModules = bundle.moduleIDs
		resolver.globalByShort = globalTypes
		normalizeTypeReferences(bundle.messages, resolver)

		activeDiagnostics.declaredTypes += bundle.declared
		activeDiagnostics.extractedTypes += bundle.matched
		activeDiagnostics.schemaDeclarations += bundle.schemaCount
		activeDiagnostics.qtDeclarations += bundle.qtCount
		activeDiagnostics.missingDeclarations = append(activeDiagnostics.missingDeclarations, bundle.missing...)

		allMessages = append(allMessages, bundle.messages...)
		allEnums = append(allEnums, bundle.enums...)
	}

	validateDuplicateDeclarations(allMessages, allEnums)
	messages := mergeMessagesByTypeName(allMessages)
	enums := mergeEnumsByTypeName(allEnums)
	for _, msg := range messages {
		if len(msg.Fields) == 0 {
			activeDiagnostics.emptyMessages = append(activeDiagnostics.emptyMessages, msg.TypeName)
		}
	}
	validateCoverageDeclarations(messages, enums)
	sort.Strings(activeDiagnostics.missingDeclarations)
	activeDiagnostics.missingDeclarations = compactStrings(activeDiagnostics.missingDeclarations)
	sort.Strings(activeDiagnostics.unresolvedDeclarations)
	activeDiagnostics.unresolvedDeclarations = compactStrings(activeDiagnostics.unresolvedDeclarations)
	sort.Strings(activeDiagnostics.declarationConflicts)
	activeDiagnostics.declarationConflicts = compactStrings(activeDiagnostics.declarationConflicts)

	resolver := newTypeResolver(messages, enums, nil, nil)

	if err := generateProtos(messages, enums, resolver, outputDir); err != nil {
		return err
	}

	validateErr := validateGeneratedProtos(outputDir, activeDiagnostics)

	printDiagnosticsSummary(activeDiagnostics)

	if strictExtractionValidation && hasValidationFailure(activeDiagnostics, validateErr) {
		if validateErr != nil {
			return fmt.Errorf("validation failed: %w", validateErr)
		}
		return errors.New("validation failed: extraction diagnostics reported unresolved or skipped output")
	}

	if validateErr != nil {
		fmt.Fprintf(os.Stderr, "Validation warning: %v\n", validateErr)
	}

	fmt.Printf("提取完成: %d 个消息, %d 个枚举\n", len(messages), len(enums))
	return nil
}

// normalizeFieldReferences 规范化一组字段的类型引用。
// SchemaRef 的 #N 引用按未知类别解析并回填实际 Kind;显式字段按已有 Kind 解析。
func normalizeFieldReferences(fields []Field, resolver *TypeResolver, contextPos int, moduleStart int, preferredPkg string) {
	resolveName := func(ref any, kind string) any {
		symbol, ok := ref.(string)
		if !ok || strings.TrimSpace(symbol) == "" {
			return ref
		}
		if typeName, resolved := resolver.ResolveTypeName(symbol, contextPos, moduleStart, preferredPkg, kind); resolved {
			return typeName
		}
		return ref
	}
	for fieldIndex := range fields {
		field := &fields[fieldIndex]
		if field.Kind == "message" || field.Kind == "enum" {
			if field.SchemaRef {
				if symbol, ok := field.T.(string); ok {
					if definition, resolved := resolver.ResolveType(symbol, contextPos, moduleStart, preferredPkg, ""); resolved {
						field.T = definition.TypeName
						if definition.Kind == "message" || definition.Kind == "enum" {
							field.Kind = definition.Kind
						}
					}
				}
				continue
			}
			field.T = resolveName(field.T, field.Kind)
		}
		if field.Kind == "map" && (field.MapValueKind == "message" || field.MapValueKind == "enum") {
			if field.SchemaRef {
				if symbol, ok := field.MapValueT.(string); ok {
					if definition, resolved := resolver.ResolveType(symbol, contextPos, moduleStart, preferredPkg, ""); resolved {
						field.MapValueT = definition.TypeName
						if definition.Kind == "message" || definition.Kind == "enum" {
							field.MapValueKind = definition.Kind
						}
					}
				}
				continue
			}
			field.MapValueT = resolveName(field.MapValueT, field.MapValueKind)
		}
	}
}

// normalizeTypeReferences 把字段引用统一转换为全限定类型名。
func normalizeTypeReferences(messages []Message, resolver *TypeResolver) {
	for messageIndex := range messages {
		message := &messages[messageIndex]
		normalizeFieldReferences(message.Fields, resolver, message.Pos, message.ModuleStart, message.Package)
	}
}

// mergeMessagesByTypeName 按全限定名合并消息并保留首次声明。
func mergeMessagesByTypeName(messages []Message) []Message {
	seen := make(map[string]bool)
	merged := make([]Message, 0, len(messages))
	for _, message := range messages {
		if seen[message.TypeName] {
			continue
		}
		seen[message.TypeName] = true
		merged = append(merged, message)
	}
	return merged
}

// mergeEnumsByTypeName 按全限定名合并枚举并保留首次声明。
func mergeEnumsByTypeName(enums []Enum) []Enum {
	seen := make(map[string]bool)
	merged := make([]Enum, 0, len(enums))
	for _, enum := range enums {
		if seen[enum.TypeName] {
			continue
		}
		seen[enum.TypeName] = true
		merged = append(merged, enum)
	}
	return merged
}

// compactStrings 清理、去重并排序诊断字符串。
func compactStrings(values []string) []string {
	if len(values) == 0 {
		return nil
	}
	compacted := values[:1]
	for _, value := range values[1:] {
		if value != compacted[len(compacted)-1] {
			compacted = append(compacted, value)
		}
	}
	return compacted
}

// hasValidationFailure 判断诊断结果是否达到失败条件。
func hasValidationFailure(diag *extractionDiagnostics, validateErr error) bool {
	if validateErr != nil {
		return true
	}
	if diag == nil {
		return false
	}
	if diag.skippedFieldObjects > 0 {
		return true
	}
	if diag.schemaParseIssues > 0 {
		return true
	}
	if len(diag.unresolvedTypeRefs) > 0 {
		return true
	}
	if len(diag.placeholderHits) > 0 {
		return true
	}
	if len(diag.missingDeclarations) > 0 {
		return true
	}
	if len(diag.unresolvedDeclarations) > 0 {
		return true
	}
	if len(diag.declarationConflicts) > 0 {
		return true
	}
	return false
}

// printDiagnosticsSummary 输出提取覆盖率和异常样本摘要。
func printDiagnosticsSummary(diag *extractionDiagnostics) {
	if diag == nil {
		return
	}

	fmt.Printf(
		"诊断汇总: fields %d/%d 解析成功, declarations %d/%d 已提取, schema=%d/%d, qt=%d/%d, duplicates=%d, ledger_schema=%d, ledger_qt=%d, skipped=%d, schema_parse_issues=%d, unresolved=%d, coverage_unresolved=%d, conflicts=%d, placeholders=%d, empty_messages=%d\n",
		diag.parsedFieldObjects,
		diag.totalFieldObjects,
		diag.extractedTypes,
		diag.declaredTypes,
		diag.schemaCovered,
		diag.schemaDeclarations,
		diag.qtCovered,
		diag.qtDeclarations,
		diag.duplicateDeclarations,
		diag.schemaLedger,
		diag.qtLedger,
		diag.skippedFieldObjects,
		diag.schemaParseIssues,
		len(diag.unresolvedTypeRefs),
		len(diag.unresolvedDeclarations),
		len(diag.declarationConflicts),
		len(diag.placeholderHits),
		len(diag.emptyMessages),
	)

	if diag.skippedFieldObjects > 0 && len(diag.skippedFieldSamples) > 0 {
		fmt.Println("字段解析失败样例:")
		for _, sample := range diag.skippedFieldSamples {
			fmt.Printf("  - %s\n", sample)
		}
	}

	if diag.schemaParseIssues > 0 && len(diag.schemaParseSamples) > 0 {
		fmt.Println("schema 解析问题样例:")
		for _, sample := range diag.schemaParseSamples {
			fmt.Printf("  - %s\n", sample)
		}
	}

	if len(diag.unresolvedTypeRefs) > 0 {
		keys := make([]string, 0, len(diag.unresolvedTypeRefs))
		for key := range diag.unresolvedTypeRefs {
			keys = append(keys, key)
		}
		sort.Strings(keys)
		fmt.Println("未解析类型引用:")
		for _, key := range keys {
			fmt.Printf("  - %s (%d)\n", key, diag.unresolvedTypeRefs[key])
		}
	}

	if len(diag.placeholderHits) > 0 {
		fmt.Println("占位字段命中:")
		for i, hit := range diag.placeholderHits {
			if i >= 20 {
				fmt.Printf("  - ... and %d more\n", len(diag.placeholderHits)-20)
				break
			}
			fmt.Printf("  - %s\n", hit)
		}
	}

	if len(diag.unresolvedDeclarations) > 0 {
		fmt.Println("未解析的唯一声明:")
		for i, sample := range diag.unresolvedDeclarations {
			if i >= 20 {
				fmt.Printf("  - ... and %d more\n", len(diag.unresolvedDeclarations)-20)
				break
			}
			fmt.Printf("  - %s\n", sample)
		}
	}

	if len(diag.declarationConflicts) > 0 {
		fmt.Println("声明冲突:")
		for i, sample := range diag.declarationConflicts {
			if i >= 20 {
				fmt.Printf("  - ... and %d more\n", len(diag.declarationConflicts)-20)
				break
			}
			fmt.Printf("  - %s\n", sample)
		}
	}

	if len(diag.missingDeclarations) > 0 {
		fmt.Println("未提取的 Proto 声明:")
		for i, typeName := range diag.missingDeclarations {
			if i >= 20 {
				fmt.Printf("  - ... and %d more\n", len(diag.missingDeclarations)-20)
				break
			}
			fmt.Printf("  - %s\n", typeName)
		}
	}
}

// declarationCoverage 比较 bundle 声明数量与实际提取数量。
// 除旧式/工厂式声明外,它独立扫描 schema 类与 QT/enumType2 枚举,
// 要求每个匹配都能在本次 bundle 的 coverage ledger 中找到条目;找不到即视为遗漏。
func declarationCoverage(text string, bundleDeclarations []coverageDeclaration, messages []Message, enums []Enum) (int, int, []string, int, int) {
	declared := make(map[string]bool)
	collect := func(re *regexp.Regexp) {
		for _, match := range re.FindAllStringSubmatch(text, -1) {
			typeName := strings.TrimSpace(match[1])
			pkg, _ := parseTypeName(typeName)
			// cursor.internal.RawBytesPreEncodedMessage 是零字段透传容器,声明处没有
			// newFieldList 回调,不属于任何渲染包;跳过而不是报缺失。
			if typeName == "cursor.internal.RawBytesPreEncodedMessage" {
				continue
			}
			if typeName != "" && !isGooglePkg(pkg) {
				declared[typeName] = true
			}
		}
	}
	collect(typeNameDeclarationRe)
	collect(messageDeclarationRe)
	collect(enumDeclarationRe)
	collect(legacyEnumDeclarationRe)

	extracted := make(map[string]bool)
	for _, message := range messages {
		extracted[message.TypeName] = true
	}
	for _, enum := range enums {
		extracted[enum.TypeName] = true
	}

	matched := 0
	missing := make([]string, 0)
	for typeName := range declared {
		if extracted[typeName] {
			matched++
			continue
		}
		missing = append(missing, typeName)
	}

	ledgerByPos := make(map[int]coverageDeclaration, len(bundleDeclarations))
	for _, declaration := range bundleDeclarations {
		ledgerByPos[declaration.Pos] = declaration
	}

	schemaCount := 0
	for _, classMatch := range schemaClassRe.FindAllStringSubmatchIndex(text, -1) {
		declaration, ok := parseSchemaClass(text, classMatch)
		if !ok {
			// 带 static $() 返回体的类即使 schema 字符串形状未识别,也必须计入覆盖;
			// 没有 ledger 条目就是未提取声明,由 strict fail-closed。
			className := ""
			if classMatch[4] >= 0 {
				className = text[classMatch[4]:classMatch[5]]
			} else if classMatch[2] >= 0 {
				className = text[classMatch[2]:classMatch[3]]
			}
			classEnd := findClassEnd(text, classMatch[1]-1)
			if classEnd != -1 && schemaReturnMarkerRe.MatchString(text[classMatch[0]:classEnd]) {
				schemaCount++
				missing = append(missing, "schema:"+className)
			}
			continue
		}
		schemaCount++
		if _, exists := ledgerByPos[declaration.ClassStart]; !exists {
			missing = append(missing, "schema:"+declaration.ShortName)
		}
	}

	qtCount := 0
	for _, qtMatch := range qtEnumFactoryRe.FindAllStringSubmatchIndex(text, -1) {
		declaration, ok := parseQTEnumDeclaration(text, qtMatch)
		if !ok {
			continue
		}
		qtCount++
		if _, exists := ledgerByPos[declaration.Pos]; !exists {
			missing = append(missing, "qt:"+declaration.EnumName)
		}
	}

	sort.Strings(missing)
	return len(declared), matched, missing, schemaCount, qtCount
}

// validateCoverageDeclarations 校验 schema/QT 声明与已合并类型的身份。
// 包前缀未解析的声明一律失败;已解析声明必须按全限定名存在,且字段/枚举值完全一致。
func validateCoverageDeclarations(messages []Message, enums []Enum) {
	messageByType := make(map[string]Message, len(messages))
	enumByType := make(map[string]Enum, len(enums))
	for _, message := range messages {
		messageByType[message.TypeName] = message
	}
	for _, enum := range enums {
		enumByType[enum.TypeName] = enum
	}

	for _, declaration := range activeCoverageDeclarations {
		switch declaration.Kind {
		case "message":
			activeDiagnostics.schemaLedger++
			if declaration.TypeName == "" {
				activeDiagnostics.missingDeclarations = append(activeDiagnostics.missingDeclarations, "schema:"+declaration.ShortName)
				activeDiagnostics.unresolvedDeclarations = append(
					activeDiagnostics.unresolvedDeclarations,
					fmt.Sprintf("schema message %s: %s", declaration.ShortName, declaration.Reason),
				)
				continue
			}
			_, exists := messageByType[declaration.TypeName]
			if !exists {
				activeDiagnostics.missingDeclarations = append(activeDiagnostics.missingDeclarations, "schema:"+declaration.TypeName)
				continue
			}
			activeDiagnostics.schemaCovered++
		case "enum":
			activeDiagnostics.qtLedger++
			if declaration.TypeName == "" {
				activeDiagnostics.missingDeclarations = append(activeDiagnostics.missingDeclarations, "qt:"+declaration.ShortName)
				activeDiagnostics.unresolvedDeclarations = append(
					activeDiagnostics.unresolvedDeclarations,
					fmt.Sprintf("qt enum %s: %s", declaration.ShortName, declaration.Reason),
				)
				continue
			}
			_, exists := enumByType[declaration.TypeName]
			if !exists {
				activeDiagnostics.missingDeclarations = append(activeDiagnostics.missingDeclarations, "qt:"+declaration.TypeName)
				continue
			}
			activeDiagnostics.qtCovered++
		}
	}

	activeDiagnostics.declaredTypes += activeDiagnostics.schemaDeclarations + activeDiagnostics.qtDeclarations
	activeDiagnostics.extractedTypes += activeDiagnostics.schemaCovered + activeDiagnostics.qtCovered
}

// validateDuplicateDeclarations 在 first-wins 合并前比较所有同名消息/枚举。
// 任一字段或枚举值不一致即记录冲突;完全一致的重复才计入 duplicates。
func validateDuplicateDeclarations(messages []Message, enums []Enum) {
	messagesByType := make(map[string][]Message)
	for _, message := range messages {
		messagesByType[message.TypeName] = append(messagesByType[message.TypeName], message)
	}
	for typeName, group := range messagesByType {
		if len(group) < 2 || isGooglePkg(pkgOf(typeName)) {
			continue
		}
		identical := true
		for _, duplicate := range group[1:] {
			if !messagesCoverageEquivalent(group[0].Fields, duplicate.Fields) {
				activeDiagnostics.declarationConflicts = append(
					activeDiagnostics.declarationConflicts,
					fmt.Sprintf("message %s: duplicate declarations differ", typeName),
				)
				identical = false
				break
			}
		}
		if identical {
			activeDiagnostics.duplicateDeclarations += len(group) - 1
		}
	}

	enumsByType := make(map[string][]Enum)
	for _, enum := range enums {
		enumsByType[enum.TypeName] = append(enumsByType[enum.TypeName], enum)
	}
	for typeName, group := range enumsByType {
		if len(group) < 2 || isGooglePkg(pkgOf(typeName)) {
			continue
		}
		identical := true
		for _, duplicate := range group[1:] {
			if !enumCoverageEquivalent(group[0].ShortName, group[0].Values, duplicate.Values) {
				activeDiagnostics.declarationConflicts = append(
					activeDiagnostics.declarationConflicts,
					fmt.Sprintf("enum %s: duplicate declarations differ", typeName),
				)
				identical = false
				break
			}
		}
		if identical {
			activeDiagnostics.duplicateDeclarations += len(group) - 1
		}
	}

}

// messagesCoverageEquivalent 比较两份消息声明的字段集合是否完全一致。
// 全限定类型名、标量类型、实际 Kind 都必须一致;未解析引用不算一致。
func messagesCoverageEquivalent(left, right []Field) bool {
	leftSorted := append([]Field(nil), left...)
	rightSorted := append([]Field(nil), right...)
	sortCoverageFields(leftSorted)
	sortCoverageFields(rightSorted)
	if len(leftSorted) != len(rightSorted) {
		return false
	}
	for index := range leftSorted {
		if !coverageFieldsMatch(leftSorted[index], rightSorted[index]) {
			return false
		}
	}
	return true
}

// coverageFieldsMatch 严格比较两个字段:编号、名称、Kind、oneof、修饰符、
// 标量类型、map 键值类型和全限定类型引用都必须一致。
func coverageFieldsMatch(a, b Field) bool {
	if a.No != b.No ||
		a.Name != b.Name ||
		a.Kind != b.Kind ||
		a.Oneof != b.Oneof ||
		a.Repeated != b.Repeated ||
		a.Opt != b.Opt ||
		a.MapKey != b.MapKey ||
		a.MapValueKind != b.MapValueKind {
		return false
	}
	switch a.Kind {
	case "scalar":
		return fmt.Sprint(a.T) == fmt.Sprint(b.T)
	case "message", "enum":
		return coverageTypeRefsEquivalent(a.T, b.T)
	case "map":
		if a.MapValueKind == "scalar" {
			return fmt.Sprint(a.MapValueT) == fmt.Sprint(b.MapValueT)
		}
		return coverageTypeRefsEquivalent(a.MapValueT, b.MapValueT)
	default:
		return true
	}
}

func sortCoverageFields(fields []Field) {
	sort.Slice(fields, func(i, j int) bool {
		if fields[i].No != fields[j].No {
			return fields[i].No < fields[j].No
		}
		return fields[i].Name < fields[j].Name
	})
}

// coverageTypeRefsEquivalent 严格比较类型引用:两侧都必须是全限定名且完全相同。
// 未解析别名、短名和 schema #N 的歧义都不再降级为 unknown。
func coverageTypeRefsEquivalent(left, right any) bool {
	leftText, leftString := left.(string)
	rightText, rightString := right.(string)
	if !leftString || !rightString {
		return fmt.Sprint(left) == fmt.Sprint(right)
	}
	if !looksLikeFullTypeName(leftText) || !looksLikeFullTypeName(rightText) {
		return false
	}
	return leftText == rightText
}

// enumCoverageEquivalent 比较两个枚举值列表;值名按渲染器规则规范化后比较。
func enumCoverageEquivalent(enumName string, left, right []EnumValue) bool {
	return enumCoverageFingerprint(enumName, left) == enumCoverageFingerprint(enumName, right)
}

// enumCoverageFingerprint 生成与顺序无关的枚举值签名。
// QT 紧凑声明使用短值名(UNSPECIFIED),makeEnum 使用全值名(AGENT_MODE_UNSPECIFIED);
// 按渲染器的同一规则剥离 EnumName_ 前缀后再比较。
func enumCoverageFingerprint(enumName string, values []EnumValue) string {
	shortName := enumName
	if idx := strings.LastIndexByte(shortName, '.'); idx >= 0 {
		shortName = shortName[idx+1:]
	}
	prefix := snakeCase(shortName) + "_"
	sorted := append([]EnumValue(nil), values...)
	sort.Slice(sorted, func(i, j int) bool {
		if sorted[i].No != sorted[j].No {
			return sorted[i].No < sorted[j].No
		}
		return sorted[i].Name < sorted[j].Name
	})
	var builder strings.Builder
	for _, value := range sorted {
		name := strings.TrimPrefix(value.Name, prefix)
		fmt.Fprintf(&builder, "%d:%s;", value.No, name)
	}
	return builder.String()
}

// validateGeneratedProtos 检查生成文件语法占位和关键 Agent 结构。
func validateGeneratedProtos(outputDir string, diag *extractionDiagnostics) error {
	entries, err := os.ReadDir(outputDir)
	if err != nil {
		return fmt.Errorf("read output dir failed: %w", err)
	}

	protoFiles := make([]string, 0, len(entries))
	for _, entry := range entries {
		if entry.IsDir() {
			continue
		}
		name := entry.Name()
		if strings.HasSuffix(name, ".proto") {
			protoFiles = append(protoFiles, name)
		}
	}
	if len(protoFiles) == 0 {
		return errors.New("no generated proto files found")
	}
	sort.Strings(protoFiles)

	for _, file := range protoFiles {
		body, readErr := os.ReadFile(filepath.Join(outputDir, file))
		if readErr != nil {
			return fmt.Errorf("read generated proto failed: %s: %w", file, readErr)
		}
		lines := strings.Split(string(body), "\n")
		for idx, line := range lines {
			if placeholderRe.MatchString(line) && diag != nil {
				hit := fmt.Sprintf("%s:%d: %s", file, idx+1, strings.TrimSpace(line))
				diag.placeholderHits = append(diag.placeholderHits, hit)
			}
		}
		if err := validateRequiredAgentShapes(file, string(body)); err != nil {
			return err
		}
	}

	parser := protoparse.Parser{
		ImportPaths:  []string{outputDir},
		LookupImport: desc.LoadFileDescriptor,
	}
	if _, parseErr := parser.ParseFiles(protoFiles...); parseErr != nil {
		return fmt.Errorf("parse generated proto failed: %w", parseErr)
	}

	return nil
}

// validateRequiredAgentShapes 校验 Agent 流控消息的必要字段形状。
func validateRequiredAgentShapes(file string, body string) error {
	if strings.Contains(body, "message ExecClientControlMessage") && !streamCloseRe.MatchString(body) {
		return fmt.Errorf("%s: ExecClientControlMessage.stream_close must be ExecClientStreamClose", file)
	}
	if strings.Contains(body, "message ShellStream") && !shellStdoutRe.MatchString(body) {
		return fmt.Errorf("%s: ShellStream.stdout must be ShellStreamStdout", file)
	}
	return nil
}
