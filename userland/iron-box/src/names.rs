// The one table of tools: (own name, standard name, function, help).
// Included by the dispatcher and by tools/user_build.rs (symlinks).
macro_rules! tool_table {
    ($m:ident) => {
        $m! {
            ("listar","ls",legacy,"lista archivos"), ("ver","cat",legacy,"muestra archivos"),
            ("decir","echo",legacy,"escribe sus argumentos"), ("donde","pwd",legacy,"carpeta actual"),
            ("crear","mkdir",legacy,"crea carpetas"), ("quitardir","rmdir",legacy,"borra carpetas vacías"),
            ("borrar","rm",legacy,"borra archivos"), ("mover","mv",legacy,"mueve o renombra"),
            ("enlazar","ln",legacy,"crea enlaces"), ("tocar","touch",legacy,"actualiza la fecha"),
            ("datos","stat",legacy,"datos de un archivo"), ("sistema","uname",legacy,"datos del sistema"),
            ("cierto","true",legacy,"termina con éxito"), ("falso","false",legacy,"termina con error"),
            ("apagar","poweroff",legacy,"apaga el equipo"), ("reiniciar","reboot",legacy,"reinicia el equipo"),
            ("cabeza","head",text::head,"primeras líneas"), ("cola","tail",text::tail,"últimas líneas"),
            ("contar","wc",text::wc,"cuenta líneas, palabras y bytes"), ("ordenar","sort",text::sort,"ordena líneas"),
            ("unicos","uniq",text::uniq,"quita líneas repetidas"), ("cortar","cut",text::cut,"corta columnas"),
            ("traducir","tr",text::tr,"cambia o borra caracteres"), ("buscar","grep",text::grep,"busca patrones"),
            ("editar","sed",text::sed,"edita un flujo"), ("duplicar","tee",text::tee,"copia la entrada a archivos"),
            ("numerar","nl",text::nl,"numera líneas"), ("invertir","rev",text::rev,"invierte cada línea"),
            ("pegar","paste",text::paste,"une líneas de varios archivos"), ("comunes","comm",text::comm,"compara listas ordenadas"),
            ("comparar","cmp",text::cmp,"compara byte a byte"), ("plegar","fold",text::fold,"parte líneas largas"),
            ("tabular","expand",text::expand,"cambia tabuladores por espacios"), ("secuencia","seq",text::seq,"escribe números"),
            ("formatear","printf",text::printf,"escribe con formato"), ("aplicar","xargs",system::xargs,"pasa la entrada como argumentos"),
            ("repetir","yes",text::yes,"repite un texto sin fin"), ("alreves","tac",text::tac,"líneas en orden inverso"),
            ("octal","od",text::od,"vuelca en octal o hexadecimal"), ("hexadecimal","hexdump",text::hexdump,"vuelca en hexadecimal"),
            ("cadenas","strings",text::strings,"extrae texto de binarios"), ("base64","base64",text::base64,"codifica en base64"),
            ("copiar","cp",files::cp,"copia archivos"), ("permisos","chmod",files::chmod,"cambia permisos"),
            ("propietario","chown",files::chown,"cambia el dueño"), ("encontrar","find",files::find,"busca archivos"),
            ("ocupado","du",files::du,"espacio usado"), ("nombrebase","basename",files::basename,"nombre sin carpeta"),
            ("carpetade","dirname",files::dirname,"carpeta de una ruta"), ("rutareal","realpath",files::realpath,"ruta absoluta"),
            ("leerenlace","readlink",files::readlink,"destino de un enlace"), ("temporal","mktemp",files::mktemp,"crea un temporal"),
            ("instalar","install",files::install,"copia fijando permisos"), ("trocear","split",files::split,"divide un archivo"),
            ("recortar","truncate",files::truncate,"cambia el tamaño"), ("volcar","dd",files::dd,"copia por bloques"),
            ("tipo","file",files::file,"tipo de un archivo"), ("arbol","tree",files::tree,"árbol de carpetas"),
            ("cual","which",system::which,"ruta de un programa"),
            ("probar","test",system::test,"evalúa una condición"), ("[","[",system::test,"evalúa una condición"),
            ("ayuda","ayuda",system::ayuda,"esta lista"),
        }
    };
}
