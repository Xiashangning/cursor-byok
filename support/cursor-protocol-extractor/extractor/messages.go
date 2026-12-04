// messages.go 解析消息声明、字段数组和字段类型信息。
package main

import (
	"errors"
	"fmt"
	"os"
	"regexp"
	"strconv"
	"strings"
)

// schemaClassDeclaration 是一次 schema 类声明的解析中间结果。
type schemaClassDeclaration struct {
	ClassName  string
	VarName    string
	ClassStart int
	Schema     string
	ShortName  string
	Refs       []string
	PkgPrefix  string
}

// parseSchemaClass 解析 schema 类匹配;ok=false 表示该 class 不是 schema 消息声明。
func parseSchemaClass(text string, classMatch []int) (schemaClassDeclaration, bool) {
	className := ""
	if classMatch[4] >= 0 {
		className = text[classMatch[4]:classMatch[5]]
	}
	varName := className
	if classMatch[2] >= 0 {
		varName = text[classMatch[2]:classMatch[3]]
	}
	if varName == "" {
		return schemaClassDeclaration{}, false
	}
	classStart := classMatch[0]
	classEnd := findClassEnd(text, classMatch[1]-1)
	if classEnd == -1 {
		return schemaClassDeclaration{}, false
	}
	classBody := text[classStart:classEnd]
	schemaMatch := schemaReturnRe.FindStringSubmatchIndex(classBody)
	if schemaMatch == nil {
		return schemaClassDeclaration{}, false
	}
	schemaStart, schemaEnd := schemaMatch[2], schemaMatch[3]
	if schemaStart < 0 {
		schemaStart, schemaEnd = schemaMatch[4], schemaMatch[5]
	}
	schema := classBody[schemaStart:schemaEnd]
	shortName := schema
	if idx := strings.IndexByte(shortName, '|'); idx >= 0 {
		shortName = shortName[:idx]
	}
	shortName = strings.TrimSpace(shortName)
	refsStart := classStart + schemaEnd + 1
	return schemaClassDeclaration{
		ClassName:  className,
		VarName:    varName,
		ClassStart: classStart,
		Schema:     schema,
		ShortName:  shortName,
		Refs:       extractSchemaRefs(text, refsStart),
		PkgPrefix:  findBasePkgPrefix(text, text[classMatch[6]:classMatch[7]], classStart),
	}, true
}

// extractMessages 从多种 bundle 语法中提取消息声明。
func extractMessages(text string, moduleStarts []int) []Message {
	var messages []Message
	activeBasePrefixCache = make(map[string]string)
	messageExists := func(typeName, varName string, moduleStart int) bool {
		for _, existing := range messages {
			if existing.TypeName == typeName && existing.VarName == varName && existing.ModuleStart == moduleStart {
				return true
			}
		}
		return false
	}

	// 形式一：变量引用继承基类并在类体中声明 typeName 和 fields。
	// 先找所有 "变量名 = class 内部类名" 定义
	// JS 变量名可以包含 $ 符号，如 B$e, qg 等
	// 需要同时捕获外部变量名和内部类名，因为字段引用可能用任一个
	classDefRe := regexp.MustCompile(`([\w$]+)\s*=\s*class\s+([\w$]+)\s+extends\s+[\w$.]+\s*\{`)
	classMatches := classDefRe.FindAllStringSubmatchIndex(text, -1)

	// 从 this.typeName 或 static typeName 读取完整类型名。
	typeNameRe := regexp.MustCompile(`(?:this\.|static\s+)typeName\s*=\s*"([\w.]+)"`)

	// 从 this.fields 或 static fields 的 newFieldList 回调读取字段数组。
	fieldsRe := regexp.MustCompile(`(?:this\.|static\s+)fields\s*=\s*[\w$]+(?:\.proto3)?\.util\.newFieldList\s*\(\s*\(*\s*\(\s*\)\s*=>\s*\[`)

	for _, classMatch := range classMatches {
		varName := text[classMatch[2]:classMatch[3]]
		internalName := text[classMatch[4]:classMatch[5]]
		classStart := classMatch[0]

		// 找到类的结束位置（匹配大括号）
		classEnd := findClassEnd(text, classMatch[1]-1)
		if classEnd == -1 {
			continue
		}

		classBody := text[classStart:classEnd]

		// 在类体内查找 typeName
		typeMatch := typeNameRe.FindStringSubmatch(classBody)
		if typeMatch == nil {
			continue
		}
		typeName := typeMatch[1]

		// 在类体内查找 fields
		fieldsMatch := fieldsRe.FindStringIndex(classBody)
		if fieldsMatch == nil {
			continue
		}

		// 找到 fields 数组的开始位置
		bracketPos := classStart + fieldsMatch[1] - 1
		fields := extractFieldArray(text, bracketPos)

		pkg, shortName := parseTypeName(typeName)
		msg := Message{
			TypeName:     typeName,
			VarName:      varName,
			InternalName: internalName,
			Fields:       fields,
			Package:      pkg,
			ShortName:    shortName,
			Pos:          classStart,
			ModuleStart:  moduleStartForPos(moduleStarts, classStart),
		}
		messages = append(messages, msg)
	}

	// 形式二：匹配转译或压缩 bundle 中连续赋值的消息声明。
	// 例如 i.runtime=n.proto3,i.typeName="agent.v1.McpArgs",i.fields=n.proto3.util.newFieldList(()=>[{...}])。
	assignmentRe := regexp.MustCompile(`([\w$]+)\.typeName\s*=\s*"([\w.]+)"\s*[,;]\s*[\w$]+\.fields\s*=\s*[\w$]+(?:\.[\w$]+)*\.util\.newFieldList\s*\(\s*\(*\s*\(\s*\)\s*=>\s*\[`)
	assignmentMatches := assignmentRe.FindAllStringSubmatchIndex(text, -1)
	for _, m := range assignmentMatches {
		varName := text[m[2]:m[3]]
		typeName := text[m[4]:m[5]]

		// 跳过已经由类体形式提取的重复消息。
		if messageExists(typeName, varName, moduleStartForPos(moduleStarts, m[0])) {
			continue
		}

		// 正则停在左方括号之前，从匹配尾部定位数组起点。
		start := m[1] - 1
		if start < 0 || start >= len(text) || text[start] != '[' {
			continue
		}
		fields := extractFieldArray(text, start)

		pkg, shortName := parseTypeName(typeName)
		messages = append(messages, Message{
			TypeName:     typeName,
			VarName:      varName,
			InternalName: "",
			Fields:       fields,
			Package:      pkg,
			ShortName:    shortName,
			Pos:          m[0],
			ModuleStart:  moduleStartForPos(moduleStarts, m[0]),
		})
	}

	// 形式三：匹配现代 @bufbuild/protobuf 工厂调用。
	// 例如 Req=A.makeMessageType("aiserver.v1.HasSeenAdRequest",()=>[{...}])。
	// 未压缩构建会在 = 与模块路径之间插入 /*@__PURE__*/ 注释,必须容忍。
	messageFactoryRe := regexp.MustCompile(`([\w$]+)\s*=\s*` + pureAnnotation + `[\w$.]+\.makeMessageType\s*\(\s*["']([\w.]+)["']\s*,\s*\(*\s*\(\s*\)\s*=>\s*\[`)
	factoryMatches := messageFactoryRe.FindAllStringSubmatchIndex(text, -1)
	for _, m := range factoryMatches {
		varName := text[m[2]:m[3]]
		typeName := text[m[4]:m[5]]
		moduleStart := moduleStartForPos(moduleStarts, m[0])
		if messageExists(typeName, varName, moduleStart) {
			continue
		}

		bracketStart := m[1] - 1
		if bracketStart < 0 || bracketStart >= len(text) || text[bracketStart] != '[' {
			continue
		}

		pkg, shortName := parseTypeName(typeName)
		messages = append(messages, Message{
			TypeName:    typeName,
			VarName:     varName,
			Fields:      extractFieldArray(text, bracketStart),
			Package:     pkg,
			ShortName:   shortName,
			Pos:         m[0],
			ModuleStart: moduleStart,
		})
	}

	// 空消息直接传字段数组，不使用延迟回调。
	// 例如 Res=A.makeMessageType("aiserver.v1.MarkAdAsSeenResponse",[])。
	emptyMessageFactoryRe := regexp.MustCompile(`([\w$]+)\s*=\s*` + pureAnnotation + `[\w$.]+\.makeMessageType\s*\(\s*["']([\w.]+)["']\s*,\s*\[`)
	emptyFactoryMatches := emptyMessageFactoryRe.FindAllStringSubmatchIndex(text, -1)
	for _, m := range emptyFactoryMatches {
		varName := text[m[2]:m[3]]
		typeName := text[m[4]:m[5]]
		moduleStart := moduleStartForPos(moduleStarts, m[0])
		if messageExists(typeName, varName, moduleStart) {
			continue
		}

		bracketStart := m[1] - 1
		if bracketStart < 0 || bracketStart >= len(text) || text[bracketStart] != '[' {
			continue
		}

		pkg, shortName := parseTypeName(typeName)
		messages = append(messages, Message{
			TypeName:    typeName,
			VarName:     varName,
			Fields:      extractFieldArray(text, bracketStart),
			Package:     pkg,
			ShortName:   shortName,
			Pos:         m[0],
			ModuleStart: moduleStart,
		})
	}

	// 形式四：schema 字符串压缩类声明(Cursor 3.22 agent/always-local bundle)。
	// class NAME extends BASE{...static $p(){return"pkg.v1."}} 提供包前缀,
	// static $(){return["TypeName|1 field 9|2 ref_field #0*",refExpr,...]} 提供字段。
	for _, classMatch := range schemaClassRe.FindAllStringSubmatchIndex(text, -1) {
		decl, ok := parseSchemaClass(text, classMatch)
		if !ok {
			continue
		}
		moduleStart := moduleStartForPos(moduleStarts, decl.ClassStart)
		if decl.PkgPrefix == "" {
			activeCoverageDeclarations = append(activeCoverageDeclarations, coverageDeclaration{
				Kind:        "message",
				Pos:         decl.ClassStart,
				ModuleStart: moduleStart,
				ShortName:   decl.ShortName,
				Reason:      "package prefix unresolved",
			})
			continue
		}

		typeName, fields, problems := parseSchemaMessage(decl.PkgPrefix, decl.Schema, decl.Refs)
		activeCoverageDeclarations = append(activeCoverageDeclarations, coverageDeclaration{
			Kind:        "message",
			Pos:         decl.ClassStart,
			ModuleStart: moduleStart,
			ShortName:   decl.ShortName,
			TypeName:    typeName,
		})
		if typeName == "" {
			continue
		}
		if len(problems) > 0 {
			activeDiagnostics.addSchemaParseIssues(typeName, problems)
			fmt.Fprintf(os.Stderr, "schema parse warning (%s): %s\n", typeName, strings.Join(problems, "; "))
		}
		if messageExists(typeName, decl.VarName, moduleStart) {
			continue
		}

		pkg, shortName := parseTypeName(typeName)
		messages = append(messages, Message{
			TypeName:     typeName,
			VarName:      decl.VarName,
			InternalName: decl.ClassName,
			Fields:       fields,
			Package:      pkg,
			ShortName:    shortName,
			Pos:          decl.ClassStart,
			ModuleStart:  moduleStart,
		})
	}

	return messages
}

// validPackagePrefix 排除 minifier 的 "..." 等非包字符串,避免把省略号
// 当作 proto package 生成非法文件名。
func validPackagePrefix(literal string) bool {
	if !strings.HasSuffix(literal, ".") {
		return false
	}
	segments := strings.Split(strings.TrimSuffix(literal, "."), ".")
	if len(segments) < 2 {
		return false
	}
	for _, segment := range segments {
		if segment == "" {
			return false
		}
		for _, r := range segment {
			if !(r == '_' || r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9') {
				return false
			}
		}
	}
	return true
}

// resolvePackageVariable 在模块范围内解析 `NAME = <expr>` 的包字符串。
// minifier 会写成 `NAME=(a,b,"pkg.v1.")`;优先取声明位置之前最近的合法赋值,
// 再回退到之后的赋值,避免被循环变量等无关的短名赋值干扰。
func resolvePackageVariable(text, name string, start, end, anchor int) string {
	if end > len(text) {
		end = len(text)
	}
	re := regexp.MustCompile(jsIdentifierBoundary + regexp.QuoteMeta(name) + `\s*=\s*`)
	matches := re.FindAllStringIndex(text[start:end], -1)
	type candidate struct {
		pos   int
		value string
	}
	var candidates []candidate
	for _, match := range matches {
		absolute := start + match[0]
		value := packageValueAt(text, start+match[1], end)
		if value != "" {
			candidates = append(candidates, candidate{pos: absolute, value: value})
		}
	}
	for index := len(candidates) - 1; index >= 0; index-- {
		if candidates[index].pos <= anchor {
			return candidates[index].value
		}
	}
	for _, entry := range candidates {
		if entry.pos > anchor {
			return entry.value
		}
	}
	return ""
}

// packageValueAt 读取赋值右侧表达式里最后一个合法包前缀。
func packageValueAt(text string, i, end int) string {
	depth := 0
	var literals []string
	for i < end {
		switch text[i] {
		case '(', '[', '{':
			depth++
		case ')', ']', '}':
			if depth == 0 {
				i = end
				continue
			}
			depth--
		case '"', '\'':
			quote := text[i]
			j := i + 1
			var b strings.Builder
			for j < end && text[j] != quote {
				if text[j] == '\\' && j+1 < end {
					b.WriteByte(text[j])
					b.WriteByte(text[j+1])
					j += 2
					continue
				}
				b.WriteByte(text[j])
				j++
			}
			if j >= end {
				return ""
			}
			literals = append(literals, b.String())
			i = j
		case ';', ',':
			if depth == 0 {
				i = end
				continue
			}
		}
		i++
	}
	for index := len(literals) - 1; index >= 0; index-- {
		if validPackagePrefix(literals[index]) {
			return literals[index]
		}
	}
	return ""
}

// findBasePkgPrefix 解析基类声明的包前缀。
// 基类体内 static $p(){return"pkg.v1."} 直接返回字面量;也可能返回变量
// ($p(){return ki},ki="origin.v1."),需要向前解析变量赋值。
// 基类与其派生类、前缀变量同处一个 webpack 模块;窗口不按字节距离截断,
// 而是限定在派生类所在模块内查找,避免跨模块同名基类串扰。
func findBasePkgPrefix(text string, baseName string, beforePos int) string {
	// 在全文本中向前查找基类声明,但只扫描派生类所在模块,避免对大 bundle
	// 反复全量扫描。同一模块内同名的基类解析结果直接复用。
	moduleStart := moduleStartForPos(activeModuleStarts, beforePos)
	searchStart := moduleStart
	if searchStart < 0 || searchStart > beforePos {
		searchStart = 0
	}
	cacheKey := fmt.Sprintf("%d:%s", searchStart, baseName)
	if prefix, ok := activeBasePrefixCache[cacheKey]; ok {
		return prefix
	}
	resolve := func() string {
		quotedBase := regexp.QuoteMeta(baseName)
		baseRe := regexp.MustCompile(`class\s+` + quotedBase + `\s+extends|` + jsIdentifierBoundary + quotedBase + `\s*=\s*class(?:\s+[\w$]+)?\s+extends`)
		window := text[searchStart:beforePos]
		for _, loc := range reverseIndexMatches(baseRe, window, len(window)) {
			baseStart := loc
			// 赋值形式的分支多消费了一个左侧边界字符,定位回基类名。
			if !strings.HasPrefix(window[baseStart:], "class ") && !strings.HasPrefix(window[baseStart:], baseName) {
				baseStart++
			}
			absoluteStart := searchStart + baseStart
			baseEnd := findClassEnd(text, absoluteStart)
			if baseEnd == -1 || baseEnd > beforePos {
				continue
			}
			baseBody := text[absoluteStart:baseEnd]
			m := pkgPrefixReturnRe.FindStringSubmatch(baseBody)
			if m == nil {
				continue
			}
			literal := m[1]
			if literal == "" {
				literal = m[2]
			}
			if literal != "" {
				if validPackagePrefix(literal) {
					return literal
				}
				continue
			}
			value := strings.TrimSpace(m[3])
			// 变量形式:在所属模块内查找 NAME = "pkg" 赋值。3.27 的压缩产物
			// 会把 const 前缀声明放在 class 之后,或写成逗号表达式。
			moduleEnd := moduleEndForPos(activeModuleStarts, beforePos, len(text))
			if prefix := resolvePackageVariable(text, value, searchStart, moduleEnd, beforePos); prefix != "" {
				return prefix
			}
		}
		return ""
	}
	prefix := resolve()
	activeBasePrefixCache[cacheKey] = prefix
	return prefix
}

// reverseIndexMatches 返回正则文本中 endPos 之前的全部匹配起点,按位置降序。
func reverseIndexMatches(re *regexp.Regexp, text string, endPos int) []int {
	matches := re.FindAllStringIndex(text[:endPos], -1)
	out := make([]int, 0, len(matches))
	for i := len(matches) - 1; i >= 0; i-- {
		out = append(out, matches[i][0])
	}
	return out
}

// extractSchemaRefs 解析 schema 字符串后的类型引用表达式列表,直到数组结束。
func extractSchemaRefs(text string, start int) []string {
	// 跳过 schema 字符串后的逗号。
	i := start
	for i < len(text) && (text[i] == ' ' || text[i] == ',') {
		i++
	}
	var refs []string
	depth := 0
	tokenStart := i
	for ; i < len(text); i++ {
		c := text[i]
		switch c {
		case '[', '(':
			depth++
		case ']', ')':
			depth--
			if depth < 0 {
				if i > tokenStart {
					refs = append(refs, strings.TrimSpace(text[tokenStart:i]))
				}
				return refs
			}
		case ',':
			if depth == 0 {
				refs = append(refs, strings.TrimSpace(text[tokenStart:i]))
				tokenStart = i + 1
			}
		}
	}
	return refs
}

// findClassEnd 查找类定义的配对右花括号。
func findClassEnd(text string, openBrace int) int {
	depth := 0
	for i := openBrace; i < len(text); i++ {
		if text[i] == '{' {
			depth++
		} else if text[i] == '}' {
			depth--
			if depth == 0 {
				return i + 1
			}
		}
	}
	return -1
}

// extractFieldArray 从左方括号位置解析完整字段数组。
func extractFieldArray(text string, start int) []Field {
	// 查找字段数组的配对右方括号。
	depth := 0
	end := start
	for i := start; i < len(text); i++ {
		if text[i] == '[' {
			depth++
		} else if text[i] == ']' {
			depth--
			if depth == 0 {
				end = i + 1
				break
			}
		}
	}

	arrayText := text[start:end]

	// 按每个花括号块解析独立字段对象。
	var fields []Field

	// 依次查找字段对象。
	fieldObjects := extractFieldObjects(arrayText)

	for _, fieldObj := range fieldObjects {
		field, parseErr := parseFieldObject(fieldObj)
		if parseErr != nil {
			activeDiagnostics.addSkippedField(fieldObj, parseErr)
			continue
		}
		activeDiagnostics.addParsedField()
		fields = append(fields, *field)
	}

	return fields
}

// extractFieldObjects 从数组文本中提取独立字段对象。
func extractFieldObjects(arrayText string) []string {
	var objects []string
	depth := 0
	start := -1

	for i := 0; i < len(arrayText); i++ {
		if arrayText[i] == '{' {
			if depth == 0 {
				start = i
			}
			depth++
		} else if arrayText[i] == '}' {
			depth--
			if depth == 0 && start >= 0 {
				objects = append(objects, arrayText[start:i+1])
				start = -1
			}
		}
	}

	return objects
}

// parseJSInteger 解析 minifier 可能输出的 JS 整数字面量(1e3、0x64 等)。
func parseJSInteger(token string) (int, bool) {
	token = strings.ReplaceAll(token, "_", "")
	if strings.HasPrefix(token, "0x") || strings.HasPrefix(token, "0X") {
		value, err := strconv.ParseInt(token[2:], 16, 64)
		return int(value), err == nil
	}
	if strings.ContainsAny(token, "eE.") {
		value, err := strconv.ParseFloat(token, 64)
		if err != nil || value != float64(int64(value)) {
			return 0, false
		}
		return int(value), true
	}
	value, err := strconv.Atoi(token)
	return value, err == nil
}

// parseFieldObject 解析包含编号、名称、类型和修饰符的单个字段对象。
func parseFieldObject(obj string) (*Field, error) {
	noMatch := noRe.FindStringSubmatch(obj)
	if noMatch == nil {
		return nil, errors.New("missing field no")
	}
	no, ok := parseJSInteger(noMatch[1])
	if !ok {
		return nil, fmt.Errorf("invalid field no: %s", noMatch[1])
	}

	nameMatch := nameRe.FindStringSubmatch(obj)
	if nameMatch == nil {
		return nil, errors.New("missing field name")
	}
	name := strings.TrimSpace(nameMatch[1])
	if !fieldNameRe.MatchString(name) {
		return nil, fmt.Errorf("invalid field name: %s", name)
	}

	kindMatch := kindRe.FindStringSubmatch(obj)
	if kindMatch == nil {
		return nil, errors.New("missing field kind")
	}
	kind := strings.TrimSpace(kindMatch[1])

	field := &Field{
		No:   no,
		Name: name,
		Kind: kind,
	}

	// 类型 T 可以是标量编号、变量名或 getEnumType 枚举调用。

	// 枚举优先匹配 getEnumType 调用。
	if enumMatch := enumTypeRe.FindStringSubmatch(obj); enumMatch != nil {
		field.T = enumMatch[1]
	} else {
		// 其余类型匹配普通 T 属性值。
		if tMatch := tRe.FindStringSubmatch(obj); tMatch != nil {
			if t, err := strconv.Atoi(tMatch[1]); err == nil {
				field.T = t
			} else {
				field.T = tMatch[1]
			}
		} else if shorthandTRe.MatchString(obj) {
			field.T = "T"
		}
	}

	// 仅在当前字段对象内检查 oneof 分组。
	if oneofMatch := oneofRe.FindStringSubmatch(obj); oneofMatch != nil {
		candidate := strings.TrimSpace(oneofMatch[1])
		if oneofNameRe.MatchString(candidate) {
			field.Oneof = candidate
		}
	}

	// 仅在当前字段对象内检查 repeated；压缩 JS 中 !0 表示真。
	if repeatedRe.MatchString(obj) {
		field.Repeated = true
	}

	// 仅在当前字段对象内检查 optional。
	if optRe.MatchString(obj) {
		field.Opt = true
	}

	// map 字段通过 K 键类型和 V 值描述共同表示。
	if field.Kind == "map" {
		if keyMatch := keyRe.FindStringSubmatch(obj); keyMatch != nil {
			field.MapKey, _ = strconv.Atoi(keyMatch[1])
		}

		// 提取 map 值类型，兼容属性顺序变化。
		if valueMatch := mapValueRe.FindStringSubmatch(obj); valueMatch != nil {
			valueObj := valueMatch[1]
			if kindMatch := mapValueKRe.FindStringSubmatch(valueObj); kindMatch != nil {
				field.MapValueKind = kindMatch[1]
			}
			if enumMatch := mapValueEnumTypeRe.FindStringSubmatch(valueObj); enumMatch != nil {
				field.MapValueKind = "enum"
				field.MapValueT = enumMatch[1]
			} else if tMatch := mapValueTRe.FindStringSubmatch(valueObj); tMatch != nil {
				if t, err := strconv.Atoi(tMatch[1]); err == nil {
					field.MapValueT = t
				} else {
					field.MapValueT = tMatch[1]
				}
			}
		}
	}

	return field, nil
}

// parseSchemaMessage 解析 "TypeName|1 field 9|2 msg_field #0*|3 map 9,#2|4 oneof_a #3 result"。
// 类型码为标量编号,#N 引用 refExprs 第 N 项,尾随单词是 oneof 分组名。
// 无法解析的字段记为 problem 并跳过,已解析字段仍返回并由调用方告警,避免静默丢字段。
func parseSchemaMessage(pkgPrefix, schema string, refExprs []string) (string, []Field, []string) {
	parts := strings.Split(schema, "|")
	typeName := pkgPrefix + parts[0]
	var fields []Field
	var problems []string

	// parseRef 解析 #N 消息引用,并去掉可选/重复后缀。
	parseRef := func(token string) (string, bool) {
		token = strings.TrimRight(token, "*?")
		idx, err := strconv.Atoi(strings.TrimPrefix(token, "#"))
		if err != nil || idx < 0 || idx >= len(refExprs) {
			return "", false
		}
		return refExprs[idx], true
	}

	for _, part := range parts[1:] {
		part = strings.TrimSpace(part)
		if part == "" {
			continue
		}
		m := schemaFieldTokenRe.FindStringSubmatch(part)
		if m == nil {
			problems = append(problems, fmt.Sprintf("unparsed token %q", part))
			continue
		}
		no, err := strconv.Atoi(m[1])
		if err != nil {
			problems = append(problems, fmt.Sprintf("invalid field number in %q", part))
			continue
		}
		name := m[2]
		rest := strings.TrimSpace(m[3])

		field := Field{No: no, Name: name}

		// 尾随标识词是 oneof 分组名。
		if oneofWord := schemaOneofWordRe.FindStringSubmatch(rest); oneofWord != nil {
			field.Oneof = oneofWord[1]
			rest = strings.TrimSpace(strings.TrimSuffix(rest, oneofWord[1]))
		}

		switch {
		case strings.HasPrefix(rest, "#"):
			// #N 或 #N* / #N? 引用类型表达式。
			ref, ok := parseRef(rest)
			if !ok {
				problems = append(problems, fmt.Sprintf("field %s: unresolved message ref %q", name, rest))
				continue
			}
			field.Opt = strings.HasSuffix(rest, "?")
			field.Repeated = strings.HasSuffix(rest, "*")
			field.Kind = "message"
			field.SchemaRef = true
			field.T = ref
		case strings.Contains(rest, ","):
			// "K,V" map 字段;K 是键标量编号,V 是标量编号或 #N 消息引用。
			kv := strings.SplitN(rest, ",", 2)
			keyNo, keyErr := strconv.Atoi(strings.TrimSpace(kv[0]))
			if keyErr != nil {
				problems = append(problems, fmt.Sprintf("field %s: invalid map key %q", name, kv[0]))
				continue
			}
			valueToken := strings.TrimSpace(kv[1])
			field.Kind = "map"
			field.MapKey = keyNo
			if strings.HasPrefix(valueToken, "#") {
				ref, ok := parseRef(valueToken)
				if !ok {
					problems = append(problems, fmt.Sprintf("field %s: unresolved map message ref %q", name, valueToken))
					continue
				}
				field.MapValueKind = "message"
				field.MapValueT = ref
				field.SchemaRef = true
			} else {
				valueNo, valueErr := strconv.Atoi(strings.TrimRight(valueToken, "*?"))
				if valueErr != nil {
					problems = append(problems, fmt.Sprintf("field %s: invalid map value %q", name, valueToken))
					continue
				}
				field.MapValueKind = "scalar"
				field.MapValueT = valueNo
			}
		default:
			// 纯标量编号,可带 ? 或 * 后缀。
			field.Opt = strings.HasSuffix(rest, "?")
			field.Repeated = strings.HasSuffix(rest, "*")
			scalarNo, scalarErr := strconv.Atoi(strings.TrimRight(rest, "?*"))
			if scalarErr != nil {
				problems = append(problems, fmt.Sprintf("field %s: invalid scalar type %q", name, rest))
				continue
			}
			field.Kind = "scalar"
			field.T = scalarNo
		}
		fields = append(fields, field)
	}
	return typeName, fields, problems
}
