/**
 * The collaboration room's strings, bundled with its page since the room is
 * served on a route of its own: a dictionary per language, each holding every
 * string English does, and `getTranslator`, which reads one by a dotted key.
 * @module
 */

import type { Translator } from '../../lib/i18n.ts';
import { isolated, isRightToLeft } from '../../lib/direction.ts';
import { localeOf } from '../../lib/locale.ts';
import { isRecord } from '../../lib/narrow.ts';

/** A dictionary shaped as `T` is, with a string wherever `T` has one. */
type Strings<T> = { readonly [K in keyof T]: T[K] extends string ? string : Strings<T[K]> };

const en = {
    pageTitle: 'SealSkin Collaboration',
    localUsername: 'You',
    settings: {
        title: 'Settings',
        microphoneLabel: 'Microphone',
        webcamLabel: 'Webcam',
    },
    alerts: {
        errorTitle: 'Error',
        dismiss: 'OK',
        webcodecsUnsupported: 'Your browser does not support WebCodecs, which is required for this feature.',
        mediaAccessError: 'Could not access your camera or microphone: {message}',
    },
    devices: {
        unlabeledDevice: '{kind} device {number}',
    },
    tooltips: {
        toggleBar: 'Show or hide the bar',
        toggleRemoteAudio: 'Mute/Unmute Audio',
        toggleRemoteVideo: 'Mute/Unmute Video',
        toggleLocalMic: 'Mute/Unmute Microphone',
        toggleLocalWebcam: 'Start/Stop Webcam',
        toggleSessionAudio: 'Mute/Unmute Session Audio',
        sessionVolume: 'Session Volume',
        reply: 'Reply',
        cancelReply: 'Cancel Reply',
        designateSpeaker: 'Designate as Speaker',
        stopApp: 'Stop',
        restartApp: 'Restart',
        swapApp: 'Swap to this app',
        cannotStopActive: 'Cannot stop active app',
        reloadStream: 'Reload Stream',
        gamingMode: 'Gaming Mode',
        lockResolution: 'Lock/Unlock Resolution',
        resizeClient: 'Resize to Client',
        invite: 'Invite someone to this session',
    },
    usernamePrompt: {
        title: 'Welcome!',
        description: 'Please choose a username to join the session.',
        placeholder: 'Your Name',
        joinButton: 'Join',
    },
    chat: {
        send: 'Send',
        inputPlaceholder: 'Type a message...',
        selfUsername: 'You',
        replyingTo: 'Replying to <b>{sender}</b>',
    },
    systemMessages: {
        userJoined: '<b>{username}</b> has joined the room.',
        userLeft: '<b>{username}</b> has left the room.',
        usernameChanged: '<b>{old_username}</b> is now known as <b>{new_username}</b>.',
        swappedApp: 'Swapped to application: {app_name}',
        systemSender: 'System',
    },
    inviteLinks: {
        participant: 'Collaborator Invite Link',
        readonly: 'Viewer Invite Link',
        copied: 'Link copied',
        failed: 'Could not copy the link',
    },
    disconnect: {
        title: 'Disconnected',
        message: 'The session has ended.',
    },
    waiting: {
        title: 'Controller is Away',
        message: 'The session is active. Waiting for the controller to resume the stream.',
    },
    startMenu: {
        launchTab: 'Launch New',
        activeTab: 'Active Sessions',
        searchPlaceholder: 'Search apps...',
        appsButton: 'APPS',
        appsTitle: 'Applications',
        loading: 'Loading...',
        activeVisible: 'Active (Visible)',
        runningBackground: 'Running (Background)',
    },
    people: {
        title: 'People',
        controller: 'Controller',
        you: '(you)',
        away: 'Away',
        roles: {
            controller: 'Runs the session',
            participant: 'Collaborator',
            readonly: 'Viewer',
        },
        micOn: 'Microphone on',
        micOff: 'Microphone off',
        cameraOn: 'Camera on',
        cameraOff: 'Camera off',
        hasInput: 'Has mouse and keyboard',
        giveInput: 'Give mouse and keyboard',
        takeInput: 'Take back mouse and keyboard',
        gamepad: 'Gamepad {number}',
    },
    roomFull: {
        title: 'Room Full',
        message: 'This room already has as many people as it allows.',
    },
};

// Spanish
const es: Strings<typeof en> = {
    pageTitle: 'Colaboración SealSkin',
    localUsername: 'Tú',
    settings: {
        title: 'Ajustes',
        microphoneLabel: 'Micrófono',
        webcamLabel: 'Cámara web',
    },
    alerts: {
        errorTitle: 'Error',
        dismiss: 'Aceptar',
        webcodecsUnsupported: 'Tu navegador no es compatible con WebCodecs, que es necesario para esta función.',
        mediaAccessError: 'No se pudo acceder a tu cámara o micrófono: {message}',
    },
    devices: {
        unlabeledDevice: 'Dispositivo {kind} {number}',
    },
    tooltips: {
        toggleBar: 'Mostrar u ocultar la barra',
        toggleRemoteAudio: 'Silenciar/Activar audio',
        toggleRemoteVideo: 'Silenciar/Activar video',
        toggleLocalMic: 'Silenciar/Activar micrófono',
        toggleLocalWebcam: 'Iniciar/Detener cámara web',
        toggleSessionAudio: 'Silenciar/Activar audio de la sesión',
        sessionVolume: 'Volumen de la sesión',
        reply: 'Responder',
        cancelReply: 'Cancelar respuesta',
        designateSpeaker: 'Designar como Orador',
        stopApp: 'Detener',
        restartApp: 'Reiniciar',
        swapApp: 'Cambiar a esta app',
        cannotStopActive: 'No se puede detener la app activa',
        reloadStream: 'Recargar transmisión',
        gamingMode: 'Modo Juego',
        lockResolution: 'Bloquear/Desbloquear resolución',
        resizeClient: 'Redimensionar al cliente',
        invite: 'Invitar a alguien a esta sesión',
    },
    usernamePrompt: {
        title: '¡Bienvenido!',
        description: 'Por favor, elige un nombre de usuario para unirte a la sesión.',
        placeholder: 'Tu nombre',
        joinButton: 'Unirse',
    },
    chat: {
        send: 'Enviar',
        inputPlaceholder: 'Escribe un mensaje...',
        selfUsername: 'Tú',
        replyingTo: 'Respondiendo a <b>{sender}</b>',
    },
    systemMessages: {
        userJoined: '<b>{username}</b> se ha unido a la sala.',
        userLeft: '<b>{username}</b> ha abandonado la sala.',
        usernameChanged: '<b>{old_username}</b> ahora es conocido como <b>{new_username}</b>.',
        swappedApp: 'Cambiado a la aplicación: {app_name}',
        systemSender: 'Sistema',
    },
    inviteLinks: {
        participant: 'Enlace de invitación de colaborador',
        readonly: 'Enlace de invitación de espectador',
        copied: 'Enlace copiado',
        failed: 'No se pudo copiar el enlace',
    },
    disconnect: {
        title: 'Desconectado',
        message: 'La sesión ha finalizado.',
    },
    waiting: {
        title: 'El controlador está ausente',
        message: 'La sesión está activa. Esperando a que el controlador reanude la transmisión.',
    },
    startMenu: {
        launchTab: 'Iniciar Nueva',
        activeTab: 'Sesiones Activas',
        searchPlaceholder: 'Buscar apps...',
        appsButton: 'APPS',
        appsTitle: 'Aplicaciones',
        loading: 'Cargando...',
        activeVisible: 'Activo (Visible)',
        runningBackground: 'Ejecutando (Segundo plano)',
    },
    people: {
        title: 'Personas',
        controller: 'Controlador',
        you: '(tú)',
        away: 'Ausente',
        roles: {
            controller: 'Dirige la sesión',
            participant: 'Colaborador',
            readonly: 'Espectador',
        },
        micOn: 'Micrófono activado',
        micOff: 'Micrófono desactivado',
        cameraOn: 'Cámara activada',
        cameraOff: 'Cámara desactivada',
        hasInput: 'Tiene el ratón y el teclado',
        giveInput: 'Ceder ratón y teclado',
        takeInput: 'Recuperar ratón y teclado',
        gamepad: 'Gamepad {number}',
    },
    roomFull: {
        title: 'Sala llena',
        message: 'Esta sala ya tiene tantas personas como permite.',
    },
};

// Chinese (Simplified)
const zh: Strings<typeof en> = {
    pageTitle: 'SealSkin 协作',
    localUsername: '您',
    settings: {
        title: '设置',
        microphoneLabel: '麦克风',
        webcamLabel: '网络摄像头',
    },
    alerts: {
        errorTitle: '错误',
        dismiss: '确定',
        webcodecsUnsupported: '您的浏览器不支持 WebCodecs，此功能需要该技术。',
        mediaAccessError: '无法访问您的摄像头或麦克风：{message}',
    },
    devices: {
        unlabeledDevice: '{kind} 设备 {number}',
    },
    tooltips: {
        toggleBar: '显示或隐藏工具栏',
        toggleRemoteAudio: '静音/取消静音音频',
        toggleRemoteVideo: '静音/取消静音视频',
        toggleLocalMic: '静音/取消静音麦克风',
        toggleLocalWebcam: '启动/停止网络摄像头',
        toggleSessionAudio: '静音/取消静音会话音频',
        sessionVolume: '会话音量',
        reply: '回复',
        cancelReply: '取消回复',
        designateSpeaker: '指定为发言人',
        stopApp: '停止',
        restartApp: '重启',
        swapApp: '切换到此应用',
        cannotStopActive: '无法停止活动应用',
        reloadStream: '重新加载流',
        gamingMode: '游戏模式',
        lockResolution: '锁定/解锁分辨率',
        resizeClient: '调整为客户端大小',
        invite: '邀请他人加入此会话',
    },
    usernamePrompt: {
        title: '欢迎！',
        description: '请选择一个用户名以加入会话。',
        placeholder: '您的名字',
        joinButton: '加入',
    },
    chat: {
        send: '发送',
        inputPlaceholder: '输入消息...',
        selfUsername: '您',
        replyingTo: '回复 <b>{sender}</b>',
    },
    systemMessages: {
        userJoined: '<b>{username}</b> 已加入房间。',
        userLeft: '<b>{username}</b> 已离开房间。',
        usernameChanged: '<b>{old_username}</b> 现已更名为 <b>{new_username}</b>。',
        swappedApp: '已切换到应用程序：{app_name}',
        systemSender: '系统',
    },
    inviteLinks: {
        participant: '协作者邀请链接',
        readonly: '观众邀请链接',
        copied: '链接已复制',
        failed: '无法复制链接',
    },
    disconnect: {
        title: '已断开连接',
        message: '会话已结束。',
    },
    waiting: {
        title: '控制者已离开',
        message: '会话处于活动状态。正在等待控制者恢复流。',
    },
    startMenu: {
        launchTab: '启动新应用',
        activeTab: '活动会话',
        searchPlaceholder: '搜索应用...',
        appsButton: '应用',
        appsTitle: '应用程序',
        loading: '加载中...',
        activeVisible: '活动 (可见)',
        runningBackground: '运行中 (后台)',
    },
    people: {
        title: '人员',
        controller: '控制者',
        you: '(您)',
        away: '已离开',
        roles: {
            controller: '主持会话',
            participant: '协作者',
            readonly: '观众',
        },
        micOn: '麦克风已开启',
        micOff: '麦克风已关闭',
        cameraOn: '摄像头已开启',
        cameraOff: '摄像头已关闭',
        hasInput: '持有鼠标和键盘',
        giveInput: '移交鼠标和键盘',
        takeInput: '收回鼠标和键盘',
        gamepad: '游戏手柄 {number}',
    },
    roomFull: {
        title: '房间已满',
        message: '此房间的人数已达上限。',
    },
};

// Hindi
const hi: Strings<typeof en> = {
    pageTitle: 'SealSkin सहयोग',
    localUsername: 'आप',
    settings: {
        title: 'सेटिंग्स',
        microphoneLabel: 'माइक्रोफ़ोन',
        webcamLabel: 'वेबकैम',
    },
    alerts: {
        errorTitle: 'त्रुटि',
        dismiss: 'ठीक है',
        webcodecsUnsupported: 'आपका ब्राउज़र WebCodecs का समर्थन नहीं करता है, जो इस सुविधा के लिए आवश्यक है।',
        mediaAccessError: 'आपके कैमरे या माइक्रोफ़ोन तक नहीं पहुँच सका: {message}',
    },
    devices: {
        unlabeledDevice: '{kind} डिवाइस {number}',
    },
    tooltips: {
        toggleBar: 'बार दिखाएँ या छिपाएँ',
        toggleRemoteAudio: 'ऑडियो म्यूट/अनम्यूट करें',
        toggleRemoteVideo: 'वीडियो म्यूट/अनम्यूट करें',
        toggleLocalMic: 'माइक्रोफ़ोन म्यूट/अनम्यूट करें',
        toggleLocalWebcam: 'वेबकैम शुरू/बंद करें',
        toggleSessionAudio: 'सत्र ऑडियो म्यूट/अनम्यूट करें',
        sessionVolume: 'सत्र वॉल्यूम',
        reply: 'उत्तर दें',
        cancelReply: 'उत्तर रद्द करें',
        designateSpeaker: 'वक्ता के रूप में नामित करें',
        stopApp: 'रोकें',
        restartApp: 'पुनरारंभ करें',
        swapApp: 'इस ऐप पर स्वैप करें',
        cannotStopActive: 'सक्रिय ऐप को रोक नहीं सकते',
        reloadStream: 'स्ट्रीम पुनः लोड करें',
        gamingMode: 'गेमिंग मोड',
        lockResolution: 'रिज़ॉल्यूशन लॉक/अनलॉक करें',
        resizeClient: 'क्लाइंट के आकार में बदलें',
        invite: 'किसी को इस सत्र में आमंत्रित करें',
    },
    usernamePrompt: {
        title: 'स्वागत है!',
        description: 'सत्र में शामिल होने के लिए कृपया एक उपयोगकर्ता नाम चुनें।',
        placeholder: 'आपका नाम',
        joinButton: 'शामिल हों',
    },
    chat: {
        send: 'भेजें',
        inputPlaceholder: 'एक संदेश लिखें...',
        selfUsername: 'आप',
        replyingTo: '<b>{sender}</b> को उत्तर दे रहे हैं',
    },
    systemMessages: {
        userJoined: '<b>{username}</b> कमरे में शामिल हो गए हैं।',
        userLeft: '<b>{username}</b> ने कमरा छोड़ दिया है।',
        usernameChanged: '<b>{old_username}</b> को अब <b>{new_username}</b> के नाम से जाना जाता है।',
        swappedApp: 'एप्लिकेशन पर स्वैप किया गया: {app_name}',
        systemSender: 'सिस्टम',
    },
    inviteLinks: {
        participant: 'सहयोगी आमंत्रण लिंक',
        readonly: 'दर्शक आमंत्रण लिंक',
        copied: 'लिंक कॉपी हो गया',
        failed: 'लिंक कॉपी नहीं हो सका',
    },
    disconnect: {
        title: 'डिस्कनेक्ट हो गया',
        message: 'सत्र समाप्त हो गया है।',
    },
    waiting: {
        title: 'नियंत्रक अनुपस्थित है',
        message: 'सत्र सक्रिय है। नियंत्रक द्वारा स्ट्रीम फिर से शुरू करने की प्रतीक्षा की जा रही है।',
    },
    startMenu: {
        launchTab: 'नया लॉन्च करें',
        activeTab: 'सक्रिय सत्र',
        searchPlaceholder: 'ऐप्स खोजें...',
        appsButton: 'ऐप्स',
        appsTitle: 'अनुप्रयोग',
        loading: 'लोड हो रहा है...',
        activeVisible: 'सक्रिय (दृश्यमान)',
        runningBackground: 'चल रहा है (पृष्ठभूमि)',
    },
    people: {
        title: 'लोग',
        controller: 'नियंत्रक',
        you: '(आप)',
        away: 'अनुपस्थित',
        roles: {
            controller: 'सत्र चलाता है',
            participant: 'सहयोगी',
            readonly: 'दर्शक',
        },
        micOn: 'माइक्रोफ़ोन चालू',
        micOff: 'माइक्रोफ़ोन बंद',
        cameraOn: 'कैमरा चालू',
        cameraOff: 'कैमरा बंद',
        hasInput: 'माउस और कीबोर्ड इनके पास',
        giveInput: 'माउस और कीबोर्ड दें',
        takeInput: 'माउस और कीबोर्ड वापस लें',
        gamepad: 'गेमपैड {number}',
    },
    roomFull: {
        title: 'कमरा भरा हुआ',
        message: 'इस कमरे में पहले से ही जितने लोग अनुमत हैं, उतने हैं।',
    },
};

// Portuguese
const pt: Strings<typeof en> = {
    pageTitle: 'Colaboração SealSkin',
    localUsername: 'Você',
    settings: {
        title: 'Configurações',
        microphoneLabel: 'Microfone',
        webcamLabel: 'Webcam',
    },
    alerts: {
        errorTitle: 'Erro',
        dismiss: 'OK',
        webcodecsUnsupported: 'Seu navegador não suporta WebCodecs, que é necessário para este recurso.',
        mediaAccessError: 'Não foi possível acessar sua câmera ou microfone: {message}',
    },
    devices: {
        unlabeledDevice: 'Dispositivo {kind} {number}',
    },
    tooltips: {
        toggleBar: 'Mostrar ou ocultar a barra',
        toggleRemoteAudio: 'Ativar/Desativar áudio',
        toggleRemoteVideo: 'Ativar/Desativar vídeo',
        toggleLocalMic: 'Ativar/Desativar microfone',
        toggleLocalWebcam: 'Iniciar/Parar webcam',
        toggleSessionAudio: 'Ativar/Desativar áudio da sessão',
        sessionVolume: 'Volume da sessão',
        reply: 'Responder',
        cancelReply: 'Cancelar resposta',
        designateSpeaker: 'Designar como Orador',
        stopApp: 'Parar',
        restartApp: 'Reiniciar',
        swapApp: 'Trocar para este app',
        cannotStopActive: 'Não é possível parar app ativo',
        reloadStream: 'Recarregar Transmissão',
        gamingMode: 'Modo Jogo',
        lockResolution: 'Bloquear/Desbloquear Resolução',
        resizeClient: 'Redimensionar para o Cliente',
        invite: 'Convidar alguém para esta sessão',
    },
    usernamePrompt: {
        title: 'Bem-vindo(a)!',
        description: 'Por favor, escolha um nome de usuário para entrar na sessão.',
        placeholder: 'Seu nome',
        joinButton: 'Entrar',
    },
    chat: {
        send: 'Enviar',
        inputPlaceholder: 'Digite uma mensagem...',
        selfUsername: 'Você',
        replyingTo: 'Respondendo a <b>{sender}</b>',
    },
    systemMessages: {
        userJoined: '<b>{username}</b> entrou na sala.',
        userLeft: '<b>{username}</b> saiu da sala.',
        usernameChanged: '<b>{old_username}</b> agora é conhecido(a) como <b>{new_username}</b>.',
        swappedApp: 'Trocado para o aplicativo: {app_name}',
        systemSender: 'Sistema',
    },
    inviteLinks: {
        participant: 'Link de convite de colaborador',
        readonly: 'Link de convite de espectador',
        copied: 'Link copiado',
        failed: 'Não foi possível copiar o link',
    },
    disconnect: {
        title: 'Desconectado',
        message: 'A sessão terminou.',
    },
    waiting: {
        title: 'O controlador está ausente',
        message: 'A sessão está ativa. Aguardando o controlador retomar a transmissão.',
    },
    startMenu: {
        launchTab: 'Iniciar Novo',
        activeTab: 'Sessões Ativas',
        searchPlaceholder: 'Pesquisar apps...',
        appsButton: 'APPS',
        appsTitle: 'Aplicativos',
        loading: 'Carregando...',
        activeVisible: 'Ativo (Visível)',
        runningBackground: 'Executando (Segundo Plano)',
    },
    people: {
        title: 'Pessoas',
        controller: 'Controlador',
        you: '(você)',
        away: 'Ausente',
        roles: {
            controller: 'Conduz a sessão',
            participant: 'Colaborador',
            readonly: 'Espectador',
        },
        micOn: 'Microfone ligado',
        micOff: 'Microfone desligado',
        cameraOn: 'Câmera ligada',
        cameraOff: 'Câmera desligada',
        hasInput: 'Está com mouse e teclado',
        giveInput: 'Passar mouse e teclado',
        takeInput: 'Retomar mouse e teclado',
        gamepad: 'Gamepad {number}',
    },
    roomFull: {
        title: 'Sala cheia',
        message: 'Esta sala já tem todas as pessoas que permite.',
    },
};

// French
const fr: Strings<typeof en> = {
    pageTitle: 'Collaboration SealSkin',
    localUsername: 'Vous',
    settings: {
        title: 'Paramètres',
        microphoneLabel: 'Microphone',
        webcamLabel: 'Webcam',
    },
    alerts: {
        errorTitle: 'Erreur',
        dismiss: 'OK',
        webcodecsUnsupported: 'Votre navigateur ne prend pas en charge WebCodecs, ce qui est requis pour cette fonctionnalité.',
        mediaAccessError: 'Impossible d\'accéder à votre caméra ou à votre microphone : {message}',
    },
    devices: {
        unlabeledDevice: 'Appareil {kind} {number}',
    },
    tooltips: {
        toggleBar: 'Afficher ou masquer la barre',
        toggleRemoteAudio: 'Activer/Désactiver l\'audio',
        toggleRemoteVideo: 'Activer/Désactiver la vidéo',
        toggleLocalMic: 'Activer/Désactiver le microphone',
        toggleLocalWebcam: 'Démarrer/Arrêter la webcam',
        toggleSessionAudio: 'Activer/Désactiver l\'audio de la session',
        sessionVolume: 'Volume de la session',
        reply: 'Répondre',
        cancelReply: 'Annuler la réponse',
        designateSpeaker: 'Désigner comme Orateur',
        stopApp: 'Arrêter',
        restartApp: 'Redémarrer',
        swapApp: 'Basculer vers cette app',
        cannotStopActive: 'Impossible d\'arrêter l\'app active',
        reloadStream: 'Recharger le flux',
        gamingMode: 'Mode Jeu',
        lockResolution: 'Verrouiller/Déverrouiller la résolution',
        resizeClient: 'Redimensionner au client',
        invite: 'Inviter quelqu\'un à cette session',
    },
    usernamePrompt: {
        title: 'Bienvenue !',
        description: 'Veuillez choisir un nom d\'utilisateur pour rejoindre la session.',
        placeholder: 'Votre nom',
        joinButton: 'Rejoindre',
    },
    chat: {
        send: 'Envoyer',
        inputPlaceholder: 'Saisissez un message...',
        selfUsername: 'Vous',
        replyingTo: 'En réponse à <b>{sender}</b>',
    },
    systemMessages: {
        userJoined: '<b>{username}</b> a rejoint la salle.',
        userLeft: '<b>{username}</b> a quitté la salle.',
        usernameChanged: '<b>{old_username}</b> est maintenant connu(e) sous le nom de <b>{new_username}</b>.',
        swappedApp: 'Basculé vers l\'application : {app_name}',
        systemSender: 'Système',
    },
    inviteLinks: {
        participant: 'Lien d\'invitation collaborateur',
        readonly: 'Lien d\'invitation spectateur',
        copied: 'Lien copié',
        failed: 'Impossible de copier le lien',
    },
    disconnect: {
        title: 'Déconnecté',
        message: 'La session est terminée.',
    },
    waiting: {
        title: 'Le contrôleur est absent',
        message: 'La session est active. En attente de la reprise du flux par le contrôleur.',
    },
    startMenu: {
        launchTab: 'Lancer nouveau',
        activeTab: 'Sessions actives',
        searchPlaceholder: 'Rechercher des apps...',
        appsButton: 'APPS',
        appsTitle: 'Applications',
        loading: 'Chargement...',
        activeVisible: 'Actif (Visible)',
        runningBackground: 'En cours (Arrière-plan)',
    },
    people: {
        title: 'Personnes',
        controller: 'Contrôleur',
        you: '(vous)',
        away: 'Absent',
        roles: {
            controller: 'Pilote la session',
            participant: 'Collaborateur',
            readonly: 'Spectateur',
        },
        micOn: 'Microphone activé',
        micOff: 'Microphone désactivé',
        cameraOn: 'Caméra activée',
        cameraOff: 'Caméra désactivée',
        hasInput: 'A la souris et le clavier',
        giveInput: 'Donner la souris et le clavier',
        takeInput: 'Reprendre la souris et le clavier',
        gamepad: 'Manette {number}',
    },
    roomFull: {
        title: 'Salle pleine',
        message: 'Cette salle accueille déjà autant de personnes qu\'elle le permet.',
    },
};

// Russian
const ru: Strings<typeof en> = {
    pageTitle: 'Совместная работа SealSkin',
    localUsername: 'Вы',
    settings: {
        title: 'Настройки',
        microphoneLabel: 'Микрофон',
        webcamLabel: 'Веб-камера',
    },
    alerts: {
        errorTitle: 'Ошибка',
        dismiss: 'ОК',
        webcodecsUnsupported: 'Ваш браузер не поддерживает WebCodecs, который необходим для этой функции.',
        mediaAccessError: 'Не удалось получить доступ к вашей камере или микрофону: {message}',
    },
    devices: {
        unlabeledDevice: 'Устройство {kind} {number}',
    },
    tooltips: {
        toggleBar: 'Показать или скрыть панель',
        toggleRemoteAudio: 'Включить/выключить звук',
        toggleRemoteVideo: 'Включить/выключить видео',
        toggleLocalMic: 'Включить/выключить микрофон',
        toggleLocalWebcam: 'Запустить/остановить веб-камеру',
        toggleSessionAudio: 'Включить/выключить звук сеанса',
        sessionVolume: 'Громкость сеанса',
        reply: 'Ответить',
        cancelReply: 'Отменить ответ',
        designateSpeaker: 'Назначить докладчиком',
        stopApp: 'Остановить',
        restartApp: 'Перезапустить',
        swapApp: 'Переключиться на это приложение',
        cannotStopActive: 'Нельзя остановить активное приложение',
        reloadStream: 'Перезагрузить поток',
        gamingMode: 'Игровой режим',
        lockResolution: 'Заблокировать/Разблокировать разрешение',
        resizeClient: 'Изменить размер под клиента',
        invite: 'Пригласить кого-то в этот сеанс',
    },
    usernamePrompt: {
        title: 'Добро пожаловать!',
        description: 'Пожалуйста, выберите имя пользователя, чтобы присоединиться к сеансу.',
        placeholder: 'Ваше имя',
        joinButton: 'Присоединиться',
    },
    chat: {
        send: 'Отправить',
        inputPlaceholder: 'Введите сообщение...',
        selfUsername: 'Вы',
        replyingTo: 'Ответ пользователю <b>{sender}</b>',
    },
    systemMessages: {
        userJoined: '<b>{username}</b> присоединился(ась) к комнате.',
        userLeft: '<b>{username}</b> покинул(а) комнату.',
        usernameChanged: '<b>{old_username}</b> теперь известен(на) как <b>{new_username}</b>.',
        swappedApp: 'Переключено на приложение: {app_name}',
        systemSender: 'Система',
    },
    inviteLinks: {
        participant: 'Ссылка-приглашение для участника',
        readonly: 'Ссылка-приглашение для зрителя',
        copied: 'Ссылка скопирована',
        failed: 'Не удалось скопировать ссылку',
    },
    disconnect: {
        title: 'Отключено',
        message: 'Сеанс завершен.',
    },
    waiting: {
        title: 'Контроллер отошел',
        message: 'Сеанс активен. Ожидание возобновления трансляции контроллером.',
    },
    startMenu: {
        launchTab: 'Запустить новое',
        activeTab: 'Активные сеансы',
        searchPlaceholder: 'Поиск приложений...',
        appsButton: 'ПРИЛОЖЕНИЯ',
        appsTitle: 'Приложения',
        loading: 'Загрузка...',
        activeVisible: 'Активно (Видимо)',
        runningBackground: 'Работает (Фон)',
    },
    people: {
        title: 'Люди',
        controller: 'Контроллер',
        you: '(вы)',
        away: 'Отошел',
        roles: {
            controller: 'Управляет сеансом',
            participant: 'Участник',
            readonly: 'Зритель',
        },
        micOn: 'Микрофон включен',
        micOff: 'Микрофон выключен',
        cameraOn: 'Камера включена',
        cameraOff: 'Камера выключена',
        hasInput: 'Управляет мышью и клавиатурой',
        giveInput: 'Передать мышь и клавиатуру',
        takeInput: 'Вернуть мышь и клавиатуру',
        gamepad: 'Геймпад {number}',
    },
    roomFull: {
        title: 'Комната заполнена',
        message: 'В этой комнате уже столько людей, сколько она допускает.',
    },
};

// German
const de: Strings<typeof en> = {
    pageTitle: 'SealSkin Kollaboration',
    localUsername: 'Sie',
    settings: {
        title: 'Einstellungen',
        microphoneLabel: 'Mikrofon',
        webcamLabel: 'Webcam',
    },
    alerts: {
        errorTitle: 'Fehler',
        dismiss: 'OK',
        webcodecsUnsupported: 'Ihr Browser unterstützt WebCodecs nicht, was für diese Funktion erforderlich ist.',
        mediaAccessError: 'Zugriff auf Ihre Kamera oder Ihr Mikrofon fehlgeschlagen: {message}',
    },
    devices: {
        unlabeledDevice: '{kind}-Gerät {number}',
    },
    tooltips: {
        toggleBar: 'Leiste ein- oder ausblenden',
        toggleRemoteAudio: 'Audio stummschalten/aktivieren',
        toggleRemoteVideo: 'Video stummschalten/aktivieren',
        toggleLocalMic: 'Mikrofon stummschalten/aktivieren',
        toggleLocalWebcam: 'Webcam starten/stoppen',
        toggleSessionAudio: 'Sitzungs-Audio stummschalten/aktivieren',
        sessionVolume: 'Sitzungslautstärke',
        reply: 'Antworten',
        cancelReply: 'Antwort abbrechen',
        designateSpeaker: 'Als Sprecher festlegen',
        stopApp: 'Stopp',
        restartApp: 'Neustart',
        swapApp: 'Zu dieser App wechseln',
        cannotStopActive: 'Aktive App kann nicht gestoppt werden',
        reloadStream: 'Stream neu laden',
        gamingMode: 'Gaming-Modus',
        lockResolution: 'Auflösung sperren/entsperren',
        resizeClient: 'Größe an Client anpassen',
        invite: 'Jemanden zu dieser Sitzung einladen',
    },
    usernamePrompt: {
        title: 'Willkommen!',
        description: 'Bitte wählen Sie einen Benutzernamen, um der Sitzung beizutreten.',
        placeholder: 'Ihr Name',
        joinButton: 'Beitreten',
    },
    chat: {
        send: 'Senden',
        inputPlaceholder: 'Nachricht eingeben...',
        selfUsername: 'Sie',
        replyingTo: 'Antwort an <b>{sender}</b>',
    },
    systemMessages: {
        userJoined: '<b>{username}</b> ist dem Raum beigetreten.',
        userLeft: '<b>{username}</b> hat den Raum verlassen.',
        usernameChanged: '<b>{old_username}</b> ist jetzt als <b>{new_username}</b> bekannt.',
        swappedApp: 'Zu Anwendung gewechselt: {app_name}',
        systemSender: 'System',
    },
    inviteLinks: {
        participant: 'Einladungslink für Mitwirkende',
        readonly: 'Zuschauer-Einladungslink',
        copied: 'Link kopiert',
        failed: 'Link konnte nicht kopiert werden',
    },
    disconnect: {
        title: 'Verbindung getrennt',
        message: 'Die Sitzung wurde beendet.',
    },
    waiting: {
        title: 'Controller ist abwesend',
        message: 'Die Sitzung ist aktiv. Warten auf Wiederaufnahme des Streams durch den Controller.',
    },
    startMenu: {
        launchTab: 'Neu starten',
        activeTab: 'Aktive Sitzungen',
        searchPlaceholder: 'Apps suchen...',
        appsButton: 'APPS',
        appsTitle: 'Anwendungen',
        loading: 'Laden...',
        activeVisible: 'Aktiv (Sichtbar)',
        runningBackground: 'Läuft (Hintergrund)',
    },
    people: {
        title: 'Personen',
        controller: 'Controller',
        you: '(Sie)',
        away: 'Abwesend',
        roles: {
            controller: 'Steuert die Sitzung',
            participant: 'Mitwirkender',
            readonly: 'Zuschauer',
        },
        micOn: 'Mikrofon an',
        micOff: 'Mikrofon aus',
        cameraOn: 'Kamera an',
        cameraOff: 'Kamera aus',
        hasInput: 'Hat Maus und Tastatur',
        giveInput: 'Maus und Tastatur übergeben',
        takeInput: 'Maus und Tastatur zurücknehmen',
        gamepad: 'Gamepad {number}',
    },
    roomFull: {
        title: 'Raum voll',
        message: 'Dieser Raum hat bereits so viele Personen, wie er zulässt.',
    },
};

// Turkish
const tr: Strings<typeof en> = {
    pageTitle: 'SealSkin İşbirliği',
    localUsername: 'Siz',
    settings: {
        title: 'Ayarlar',
        microphoneLabel: 'Mikrofon',
        webcamLabel: 'Web Kamerası',
    },
    alerts: {
        errorTitle: 'Hata',
        dismiss: 'Tamam',
        webcodecsUnsupported: 'Tarayıcınız bu özellik için gerekli olan WebCodecs\'i desteklemiyor.',
        mediaAccessError: 'Kameranıza veya mikrofonunuza erişilemedi: {message}',
    },
    devices: {
        unlabeledDevice: '{kind} cihazı {number}',
    },
    tooltips: {
        toggleBar: 'Çubuğu göster veya gizle',
        toggleRemoteAudio: 'Sesi Aç/Kapat',
        toggleRemoteVideo: 'Videoyu Aç/Kapat',
        toggleLocalMic: 'Mikrofonu Aç/Kapat',
        toggleLocalWebcam: 'Web Kamerasını Başlat/Durdur',
        toggleSessionAudio: 'Oturum Sesini Aç/Kapat',
        sessionVolume: 'Oturum Sesi',
        reply: 'Yanıtla',
        cancelReply: 'Yanıtı İptal Et',
        designateSpeaker: 'Konuşmacı Olarak Belirle',
        stopApp: 'Durdur',
        restartApp: 'Yeniden Başlat',
        swapApp: 'Bu uygulamaya geç',
        cannotStopActive: 'Aktif uygulama durdurulamaz',
        reloadStream: 'Yayını Yenile',
        gamingMode: 'Oyun Modu',
        lockResolution: 'Çözünürlüğü Kilitle/Kilidini Aç',
        resizeClient: 'İstemciye Göre Yeniden Boyutlandır',
        invite: 'Birini bu oturuma davet et',
    },
    usernamePrompt: {
        title: 'Hoş geldiniz!',
        description: 'Oturuma katılmak için lütfen bir kullanıcı adı seçin.',
        placeholder: 'Adınız',
        joinButton: 'Katıl',
    },
    chat: {
        send: 'Gönder',
        inputPlaceholder: 'Bir mesaj yazın...',
        selfUsername: 'Siz',
        replyingTo: '<b>{sender}</b> adlı kişiye yanıt veriliyor',
    },
    systemMessages: {
        userJoined: '<b>{username}</b> odaya katıldı.',
        userLeft: '<b>{username}</b> odadan ayrıldı.',
        usernameChanged: '<b>{old_username}</b> artık <b>{new_username}</b> olarak biliniyor.',
        swappedApp: 'Uygulamaya geçildi: {app_name}',
        systemSender: 'Sistem',
    },
    inviteLinks: {
        participant: 'İşbirliği Davet Bağlantısı',
        readonly: 'İzleyici Davet Bağlantısı',
        copied: 'Bağlantı kopyalandı',
        failed: 'Bağlantı kopyalanamadı',
    },
    disconnect: {
        title: 'Bağlantı Kesildi',
        message: 'Oturum sona erdi.',
    },
    waiting: {
        title: 'Kontrolcü Uzakta',
        message: 'Oturum aktif. Kontrolcünün yayını sürdürmesi bekleniyor.',
    },
    startMenu: {
        launchTab: 'Yeni Başlat',
        activeTab: 'Aktif Oturumlar',
        searchPlaceholder: 'Uygulamaları ara...',
        appsButton: 'UYGULAMALAR',
        appsTitle: 'Uygulamalar',
        loading: 'Yükleniyor...',
        activeVisible: 'Aktif (Görünür)',
        runningBackground: 'Çalışıyor (Arka Plan)',
    },
    people: {
        title: 'Kişiler',
        controller: 'Kontrolcü',
        you: '(siz)',
        away: 'Uzakta',
        roles: {
            controller: 'Oturumu yönetir',
            participant: 'İşbirlikçi',
            readonly: 'İzleyici',
        },
        micOn: 'Mikrofon açık',
        micOff: 'Mikrofon kapalı',
        cameraOn: 'Kamera açık',
        cameraOff: 'Kamera kapalı',
        hasInput: 'Fare ve klavye onda',
        giveInput: 'Fare ve klavyeyi ver',
        takeInput: 'Fare ve klavyeyi geri al',
        gamepad: 'Oyun Kumandası {number}',
    },
    roomFull: {
        title: 'Oda Dolu',
        message: 'Bu oda izin verdiği kadar kişiyle zaten dolu.',
    },
};

// Italian
const it: Strings<typeof en> = {
    pageTitle: 'Collaborazione SealSkin',
    localUsername: 'Tu',
    settings: {
        title: 'Impostazioni',
        microphoneLabel: 'Microfono',
        webcamLabel: 'Webcam',
    },
    alerts: {
        errorTitle: 'Errore',
        dismiss: 'OK',
        webcodecsUnsupported: 'Il tuo browser non supporta WebCodecs, necessario per questa funzionalità.',
        mediaAccessError: 'Impossibile accedere alla tua fotocamera o al tuo microfono: {message}',
    },
    devices: {
        unlabeledDevice: 'Dispositivo {kind} {number}',
    },
    tooltips: {
        toggleBar: 'Mostra o nascondi la barra',
        toggleRemoteAudio: 'Attiva/Disattiva audio',
        toggleRemoteVideo: 'Attiva/Disattiva video',
        toggleLocalMic: 'Attiva/Disattiva microfono',
        toggleLocalWebcam: 'Avvia/Interrompi webcam',
        toggleSessionAudio: 'Attiva/Disattiva audio della sessione',
        sessionVolume: 'Volume della sessione',
        reply: 'Rispondi',
        cancelReply: 'Annulla risposta',
        designateSpeaker: 'Designa come Relatore',
        stopApp: 'Stop',
        restartApp: 'Riavvia',
        swapApp: 'Passa a questa app',
        cannotStopActive: 'Impossibile fermare app attiva',
        reloadStream: 'Ricarica Stream',
        gamingMode: 'Modalità Gioco',
        lockResolution: 'Blocca/Sblocca risoluzione',
        resizeClient: 'Ridimensiona al client',
        invite: 'Invita qualcuno a questa sessione',
    },
    usernamePrompt: {
        title: 'Benvenuto!',
        description: 'Scegli un nome utente per partecipare alla sessione.',
        placeholder: 'Il tuo nome',
        joinButton: 'Partecipa',
    },
    chat: {
        send: 'Invia',
        inputPlaceholder: 'Scrivi un messaggio...',
        selfUsername: 'Tu',
        replyingTo: 'In risposta a <b>{sender}</b>',
    },
    systemMessages: {
        userJoined: '<b>{username}</b> è entrato/a nella stanza.',
        userLeft: '<b>{username}</b> ha lasciato la stanza.',
        usernameChanged: '<b>{old_username}</b> è ora conosciuto/a come <b>{new_username}</b>.',
        swappedApp: 'Passato all\'applicazione: {app_name}',
        systemSender: 'Sistema',
    },
    inviteLinks: {
        participant: 'Link di invito collaboratore',
        readonly: 'Link di invito spettatore',
        copied: 'Link copiato',
        failed: 'Impossibile copiare il link',
    },
    disconnect: {
        title: 'Disconnesso',
        message: 'La sessione è terminata.',
    },
    waiting: {
        title: 'Il controllore è assente',
        message: 'La sessione è attiva. In attesa che il controllore riprenda lo stream.',
    },
    startMenu: {
        launchTab: 'Avvia Nuovo',
        activeTab: 'Sessioni Attive',
        searchPlaceholder: 'Cerca app...',
        appsButton: 'APP',
        appsTitle: 'Applicazioni',
        loading: 'Caricamento...',
        activeVisible: 'Attivo (Visibile)',
        runningBackground: 'In esecuzione (Background)',
    },
    people: {
        title: 'Persone',
        controller: 'Controllore',
        you: '(tu)',
        away: 'Assente',
        roles: {
            controller: 'Guida la sessione',
            participant: 'Collaboratore',
            readonly: 'Spettatore',
        },
        micOn: 'Microfono attivo',
        micOff: 'Microfono disattivato',
        cameraOn: 'Videocamera attiva',
        cameraOff: 'Videocamera disattivata',
        hasInput: 'Ha mouse e tastiera',
        giveInput: 'Cedi mouse e tastiera',
        takeInput: 'Riprendi mouse e tastiera',
        gamepad: 'Gamepad {number}',
    },
    roomFull: {
        title: 'Stanza piena',
        message: 'Questa stanza ha già tutte le persone che consente.',
    },
};

// Dutch
const nl: Strings<typeof en> = {
    pageTitle: 'SealSkin Samenwerking',
    localUsername: 'Jij',
    settings: {
        title: 'Instellingen',
        microphoneLabel: 'Microfoon',
        webcamLabel: 'Webcam',
    },
    alerts: {
        errorTitle: 'Fout',
        dismiss: 'OK',
        webcodecsUnsupported: 'Uw browser ondersteunt geen WebCodecs, wat vereist is voor deze functie.',
        mediaAccessError: 'Kon geen toegang krijgen tot uw camera of microfoon: {message}',
    },
    devices: {
        unlabeledDevice: '{kind}-apparaat {number}',
    },
    tooltips: {
        toggleBar: 'Balk tonen of verbergen',
        toggleRemoteAudio: 'Audio dempen/dempen opheffen',
        toggleRemoteVideo: 'Video dempen/dempen opheffen',
        toggleLocalMic: 'Microfoon dempen/dempen opheffen',
        toggleLocalWebcam: 'Webcam starten/stoppen',
        toggleSessionAudio: 'Sessieaudio dempen/dempen opheffen',
        sessionVolume: 'Sessievolume',
        reply: 'Beantwoorden',
        cancelReply: 'Antwoord annuleren',
        designateSpeaker: 'Aanwijzen als spreker',
        stopApp: 'Stoppen',
        restartApp: 'Herstarten',
        swapApp: 'Wissel naar deze app',
        cannotStopActive: 'Kan actieve app niet stoppen',
        reloadStream: 'Stream herladen',
        gamingMode: 'Gamingmodus',
        lockResolution: 'Resolutie vergrendelen/ontgrendelen',
        resizeClient: 'Formaat aanpassen aan client',
        invite: 'Nodig iemand uit voor deze sessie',
    },
    usernamePrompt: {
        title: 'Welkom!',
        description: 'Kies een gebruikersnaam om deel te nemen aan de sessie.',
        placeholder: 'Jouw naam',
        joinButton: 'Deelnemen',
    },
    chat: {
        send: 'Verzenden',
        inputPlaceholder: 'Typ een bericht...',
        selfUsername: 'Jij',
        replyingTo: 'Antwoord op <b>{sender}</b>',
    },
    systemMessages: {
        userJoined: '<b>{username}</b> is de kamer binnengekomen.',
        userLeft: '<b>{username}</b> heeft de kamer verlaten.',
        usernameChanged: '<b>{old_username}</b> is nu bekend als <b>{new_username}</b>.',
        swappedApp: 'Gewisseld naar applicatie: {app_name}',
        systemSender: 'Systeem',
    },
    inviteLinks: {
        participant: 'Uitnodigingslink voor deelnemer',
        readonly: 'Uitnodigingslink voor kijker',
        copied: 'Link gekopieerd',
        failed: 'Kon de link niet kopiëren',
    },
    disconnect: {
        title: 'Verbinding verbroken',
        message: 'De sessie is beëindigd.',
    },
    waiting: {
        title: 'Controller is afwezig',
        message: 'De sessie is actief. Wachten tot de controller de stream hervat.',
    },
    startMenu: {
        launchTab: 'Nieuwe starten',
        activeTab: 'Actieve sessies',
        searchPlaceholder: 'Apps zoeken...',
        appsButton: 'APPS',
        appsTitle: 'Applicaties',
        loading: 'Laden...',
        activeVisible: 'Actief (Zichtbaar)',
        runningBackground: 'Draait (Achtergrond)',
    },
    people: {
        title: 'Personen',
        controller: 'Controller',
        you: '(jij)',
        away: 'Afwezig',
        roles: {
            controller: 'Bestuurt de sessie',
            participant: 'Deelnemer',
            readonly: 'Kijker',
        },
        micOn: 'Microfoon aan',
        micOff: 'Microfoon uit',
        cameraOn: 'Camera aan',
        cameraOff: 'Camera uit',
        hasInput: 'Heeft muis en toetsenbord',
        giveInput: 'Muis en toetsenbord geven',
        takeInput: 'Muis en toetsenbord terugnemen',
        gamepad: 'Gamepad {number}',
    },
    roomFull: {
        title: 'Kamer vol',
        message: 'Deze kamer heeft al zoveel personen als ze toestaat.',
    },
};

// Arabic
const ar: Strings<typeof en> = {
    pageTitle: 'تعاون SealSkin',
    localUsername: 'أنت',
    settings: {
        title: 'الإعدادات',
        microphoneLabel: 'الميكروفون',
        webcamLabel: 'كاميرا الويب',
    },
    alerts: {
        errorTitle: 'خطأ',
        dismiss: 'موافق',
        webcodecsUnsupported: 'متصفحك لا يدعم WebCodecs، وهو مطلوب لهذه الميزة.',
        mediaAccessError: 'تعذر الوصول إلى الكاميرا أو الميكروفون: {message}',
    },
    devices: {
        unlabeledDevice: 'جهاز {kind} {number}',
    },
    tooltips: {
        toggleBar: 'إظهار الشريط أو إخفاؤه',
        toggleRemoteAudio: 'كتم/إلغاء كتم الصوت',
        toggleRemoteVideo: 'كتم/إلغاء كتم الفيديو',
        toggleLocalMic: 'كتم/إلغاء كتم الميكروفون',
        toggleLocalWebcam: 'بدء/إيقاف كاميرا الويب',
        toggleSessionAudio: 'كتم/إلغاء كتم صوت الجلسة',
        sessionVolume: 'مستوى صوت الجلسة',
        reply: 'رد',
        cancelReply: 'إلغاء الرد',
        designateSpeaker: 'تعيين كمتحدث',
        stopApp: 'إيقاف',
        restartApp: 'إعادة تشغيل',
        swapApp: 'التبديل إلى هذا التطبيق',
        cannotStopActive: 'لا يمكن إيقاف التطبيق النشط',
        reloadStream: 'إعادة تحميل البث',
        gamingMode: 'وضع الألعاب',
        lockResolution: 'قفل/إلغاء قفل الدقة',
        resizeClient: 'تغيير الحجم ليناسب العميل',
        invite: 'دعوة شخص ما إلى هذه الجلسة',
    },
    usernamePrompt: {
        title: 'أهلاً بك!',
        description: 'الرجاء اختيار اسم مستخدم للانضمام إلى الجلسة.',
        placeholder: 'اسمك',
        joinButton: 'انضمام',
    },
    chat: {
        send: 'إرسال',
        inputPlaceholder: 'اكتب رسالة...',
        selfUsername: 'أنت',
        replyingTo: 'ردًا على <b>{sender}</b>',
    },
    systemMessages: {
        userJoined: '<b>{username}</b> انضم إلى الغرفة.',
        userLeft: '<b>{username}</b> غادر الغرفة.',
        usernameChanged: '<b>{old_username}</b> يُعرف الآن باسم <b>{new_username}</b>.',
        swappedApp: 'تم التبديل إلى التطبيق: {app_name}',
        systemSender: 'النظام',
    },
    inviteLinks: {
        participant: 'رابط دعوة متعاون',
        readonly: 'رابط دعوة مشاهد',
        copied: 'تم نسخ الرابط',
        failed: 'تعذر نسخ الرابط',
    },
    disconnect: {
        title: 'انقطع الاتصال',
        message: 'انتهت الجلسة.',
    },
    waiting: {
        title: 'المتحكم غائب',
        message: 'الجلسة نشطة. في انتظار استئناف البث من قبل المتحكم.',
    },
    startMenu: {
        launchTab: 'تشغيل جديد',
        activeTab: 'الجلسات النشطة',
        searchPlaceholder: 'البحث عن تطبيقات...',
        appsButton: 'تطبيقات',
        appsTitle: 'التطبيقات',
        loading: 'جاري التحميل...',
        activeVisible: 'نشط (مرئي)',
        runningBackground: 'قيد التشغيل (في الخلفية)',
    },
    people: {
        title: 'الأشخاص',
        controller: 'المتحكم',
        you: '(أنت)',
        away: 'غائب',
        roles: {
            controller: 'يدير الجلسة',
            participant: 'متعاون',
            readonly: 'مشاهد',
        },
        micOn: 'الميكروفون مفعّل',
        micOff: 'الميكروفون متوقف',
        cameraOn: 'الكاميرا مفعّلة',
        cameraOff: 'الكاميرا متوقفة',
        hasInput: 'لديه الفأرة ولوحة المفاتيح',
        giveInput: 'تسليم الفأرة ولوحة المفاتيح',
        takeInput: 'استعادة الفأرة ولوحة المفاتيح',
        gamepad: 'جهاز التحكم {number}',
    },
    roomFull: {
        title: 'الغرفة ممتلئة',
        message: 'بلغت هذه الغرفة الحد الأقصى المسموح به من الأشخاص.',
    },
};

// Korean
const ko: Strings<typeof en> = {
    pageTitle: 'SealSkin 협업',
    localUsername: '나',
    settings: {
        title: '설정',
        microphoneLabel: '마이크',
        webcamLabel: '웹캠',
    },
    alerts: {
        errorTitle: '오류',
        dismiss: '확인',
        webcodecsUnsupported: '브라우저가 이 기능에 필요한 WebCodecs를 지원하지 않습니다.',
        mediaAccessError: '카메라 또는 마이크에 액세스할 수 없습니다: {message}',
    },
    devices: {
        unlabeledDevice: '{kind} 장치 {number}',
    },
    tooltips: {
        toggleBar: '막대 표시 또는 숨기기',
        toggleRemoteAudio: '오디오 음소거/음소거 해제',
        toggleRemoteVideo: '비디오 음소거/음소거 해제',
        toggleLocalMic: '마이크 음소거/음소거 해제',
        toggleLocalWebcam: '웹캠 시작/중지',
        toggleSessionAudio: '세션 오디오 음소거/음소거 해제',
        sessionVolume: '세션 볼륨',
        reply: '답장',
        cancelReply: '답장 취소',
        designateSpeaker: '발표자로 지정',
        stopApp: '중지',
        restartApp: '재시작',
        swapApp: '이 앱으로 전환',
        cannotStopActive: '활성 앱을 중지할 수 없음',
        reloadStream: '스트림 새로 고침',
        gamingMode: '게임 모드',
        lockResolution: '해상도 잠금/잠금 해제',
        resizeClient: '클라이언트에 맞게 크기 조정',
        invite: '이 세션에 누군가를 초대',
    },
    usernamePrompt: {
        title: '환영합니다!',
        description: '세션에 참여하려면 사용자 이름을 선택하세요.',
        placeholder: '이름',
        joinButton: '참여',
    },
    chat: {
        send: '보내기',
        inputPlaceholder: '메시지를 입력하세요...',
        selfUsername: '나',
        replyingTo: '<b>{sender}</b>에게 답장 중',
    },
    systemMessages: {
        userJoined: '<b>{username}</b>님이 방에 참여했습니다.',
        userLeft: '<b>{username}</b>님이 방을 나갔습니다.',
        usernameChanged: '<b>{old_username}</b>님의 이름이 <b>{new_username}</b>(으)로 변경되었습니다.',
        swappedApp: '애플리케이션으로 전환됨: {app_name}',
        systemSender: '시스템',
    },
    inviteLinks: {
        participant: '협업자 초대 링크',
        readonly: '관전자 초대 링크',
        copied: '링크가 복사되었습니다',
        failed: '링크를 복사할 수 없습니다',
    },
    disconnect: {
        title: '연결 끊김',
        message: '세션이 종료되었습니다.',
    },
    waiting: {
        title: '컨트롤러 부재 중',
        message: '세션이 활성 상태입니다. 컨트롤러가 스트림을 재개하기를 기다리는 중입니다.',
    },
    startMenu: {
        launchTab: '새로 시작',
        activeTab: '활성 세션',
        searchPlaceholder: '앱 검색...',
        appsButton: '앱',
        appsTitle: '애플리케이션',
        loading: '로딩 중...',
        activeVisible: '활성 (표시됨)',
        runningBackground: '실행 중 (백그라운드)',
    },
    people: {
        title: '참여자',
        controller: '컨트롤러',
        you: '(나)',
        away: '부재 중',
        roles: {
            controller: '세션 진행',
            participant: '협업자',
            readonly: '관전자',
        },
        micOn: '마이크 켜짐',
        micOff: '마이크 꺼짐',
        cameraOn: '카메라 켜짐',
        cameraOff: '카메라 꺼짐',
        hasInput: '마우스와 키보드 사용 중',
        giveInput: '마우스와 키보드 넘겨주기',
        takeInput: '마우스와 키보드 되찾기',
        gamepad: '게임패드 {number}',
    },
    roomFull: {
        title: '방이 가득 참',
        message: '이 방은 이미 허용된 인원이 모두 찼습니다.',
    },
};

// Japanese
const ja: Strings<typeof en> = {
    pageTitle: 'SealSkin コラボレーション',
    localUsername: 'あなた',
    settings: {
        title: '設定',
        microphoneLabel: 'マイク',
        webcamLabel: 'ウェブカメラ',
    },
    alerts: {
        errorTitle: 'エラー',
        dismiss: 'OK',
        webcodecsUnsupported: 'お使いのブラウザは、この機能に必要なWebCodecsをサポートしていません。',
        mediaAccessError: 'カメラまたはマイクにアクセスできませんでした：{message}',
    },
    devices: {
        unlabeledDevice: '{kind}デバイス{number}',
    },
    tooltips: {
        toggleBar: 'バーの表示を切り替え',
        toggleRemoteAudio: '音声のミュート/ミュート解除',
        toggleRemoteVideo: 'ビデオのミュート/ミュート解除',
        toggleLocalMic: 'マイクのミュート/ミュート解除',
        toggleLocalWebcam: 'ウェブカメラの開始/停止',
        toggleSessionAudio: 'セッション音声のミュート/ミュート解除',
        sessionVolume: 'セッションの音量',
        reply: '返信',
        cancelReply: '返信をキャンセル',
        designateSpeaker: 'スピーカーに指定',
        stopApp: '停止',
        restartApp: '再起動',
        swapApp: 'このアプリに切り替え',
        cannotStopActive: 'アクティブなアプリは停止できません',
        reloadStream: 'ストリームを再読み込み',
        gamingMode: 'ゲーミングモード',
        lockResolution: '解像度をロック/ロック解除',
        resizeClient: 'クライアントに合わせてサイズ変更',
        invite: 'このセッションに誰かを招待',
    },
    usernamePrompt: {
        title: 'ようこそ！',
        description: 'セッションに参加するためのユーザー名を選択してください。',
        placeholder: 'あなたの名前',
        joinButton: '参加',
    },
    chat: {
        send: '送信',
        inputPlaceholder: 'メッセージを入力...',
        selfUsername: 'あなた',
        replyingTo: '<b>{sender}</b>に返信中',
    },
    systemMessages: {
        userJoined: '<b>{username}</b>がルームに参加しました。',
        userLeft: '<b>{username}</b>がルームを退出しました。',
        usernameChanged: '<b>{old_username}</b>は<b>{new_username}</b>に名前を変更しました。',
        swappedApp: 'アプリケーションに切り替えました: {app_name}',
        systemSender: 'システム',
    },
    inviteLinks: {
        participant: 'コラボレーター招待リンク',
        readonly: '観戦者招待リンク',
        copied: 'リンクをコピーしました',
        failed: 'リンクをコピーできませんでした',
    },
    disconnect: {
        title: '切断されました',
        message: 'セッションは終了しました。',
    },
    waiting: {
        title: 'コントローラーが離席中',
        message: 'セッションはアクティブです。コントローラーがストリームを再開するのを待機しています。',
    },
    startMenu: {
        launchTab: '新規起動',
        activeTab: 'アクティブなセッション',
        searchPlaceholder: 'アプリを検索...',
        appsButton: 'アプリ',
        appsTitle: 'アプリケーション',
        loading: '読み込み中...',
        activeVisible: 'アクティブ (表示)',
        runningBackground: '実行中 (バックグラウンド)',
    },
    people: {
        title: 'メンバー',
        controller: 'コントローラー',
        you: '(あなた)',
        away: '離席中',
        roles: {
            controller: 'セッションを操作',
            participant: 'コラボレーター',
            readonly: '観戦者',
        },
        micOn: 'マイク オン',
        micOff: 'マイク オフ',
        cameraOn: 'カメラ オン',
        cameraOff: 'カメラ オフ',
        hasInput: 'マウスとキーボードを操作中',
        giveInput: 'マウスとキーボードを渡す',
        takeInput: 'マウスとキーボードを取り戻す',
        gamepad: 'ゲームパッド {number}',
    },
    roomFull: {
        title: 'ルーム満員',
        message: 'このルームは参加できる人数の上限に達しています。',
    },
};

// Vietnamese
const vi: Strings<typeof en> = {
    pageTitle: 'Hợp tác SealSkin',
    localUsername: 'Bạn',
    settings: {
        title: 'Cài đặt',
        microphoneLabel: 'Micrô',
        webcamLabel: 'Webcam',
    },
    alerts: {
        errorTitle: 'Lỗi',
        dismiss: 'OK',
        webcodecsUnsupported: 'Trình duyệt của bạn không hỗ trợ WebCodecs, yêu cầu cho tính năng này.',
        mediaAccessError: 'Không thể truy cập máy ảnh hoặc micrô của bạn: {message}',
    },
    devices: {
        unlabeledDevice: 'Thiết bị {kind} {number}',
    },
    tooltips: {
        toggleBar: 'Hiện hoặc ẩn thanh',
        toggleRemoteAudio: 'Tắt/Bật âm thanh',
        toggleRemoteVideo: 'Tắt/Bật video',
        toggleLocalMic: 'Tắt/Bật micrô',
        toggleLocalWebcam: 'Bắt đầu/Dừng webcam',
        toggleSessionAudio: 'Tắt/Bật âm thanh phiên',
        sessionVolume: 'Âm lượng phiên',
        reply: 'Trả lời',
        cancelReply: 'Hủy trả lời',
        designateSpeaker: 'Chỉ định làm người phát biểu',
        stopApp: 'Dừng',
        restartApp: 'Khởi động lại',
        swapApp: 'Chuyển sang ứng dụng này',
        cannotStopActive: 'Không thể dừng ứng dụng đang hoạt động',
        reloadStream: 'Tải lại luồng',
        gamingMode: 'Chế độ chơi game',
        lockResolution: 'Khóa/Mở khóa độ phân giải',
        resizeClient: 'Thay đổi kích thước theo máy khách',
        invite: 'Mời ai đó vào phiên này',
    },
    usernamePrompt: {
        title: 'Chào mừng!',
        description: 'Vui lòng chọn tên người dùng để tham gia phiên.',
        placeholder: 'Tên của bạn',
        joinButton: 'Tham gia',
    },
    chat: {
        send: 'Gửi',
        inputPlaceholder: 'Nhập tin nhắn...',
        selfUsername: 'Bạn',
        replyingTo: 'Đang trả lời <b>{sender}</b>',
    },
    systemMessages: {
        userJoined: '<b>{username}</b> đã tham gia phòng.',
        userLeft: '<b>{username}</b> đã rời phòng.',
        usernameChanged: '<b>{old_username}</b> bây giờ được biết đến với tên <b>{new_username}</b>.',
        swappedApp: 'Đã chuyển sang ứng dụng: {app_name}',
        systemSender: 'Hệ thống',
    },
    inviteLinks: {
        participant: 'Liên kết mời cộng tác viên',
        readonly: 'Liên kết mời người xem',
        copied: 'Đã sao chép liên kết',
        failed: 'Không thể sao chép liên kết',
    },
    disconnect: {
        title: 'Đã ngắt kết nối',
        message: 'Phiên đã kết thúc.',
    },
    waiting: {
        title: 'Người điều khiển vắng mặt',
        message: 'Phiên đang hoạt động. Đang chờ người điều khiển tiếp tục luồng.',
    },
    startMenu: {
        launchTab: 'Khởi chạy mới',
        activeTab: 'Các phiên đang hoạt động',
        searchPlaceholder: 'Tìm kiếm ứng dụng...',
        appsButton: 'ỨNG DỤNG',
        appsTitle: 'Ứng dụng',
        loading: 'Đang tải...',
        activeVisible: 'Đang hoạt động (Hiển thị)',
        runningBackground: 'Đang chạy (Nền)',
    },
    people: {
        title: 'Mọi người',
        controller: 'Người điều khiển',
        you: '(bạn)',
        away: 'Vắng mặt',
        roles: {
            controller: 'Vận hành phiên',
            participant: 'Cộng tác viên',
            readonly: 'Người xem',
        },
        micOn: 'Micrô đang bật',
        micOff: 'Micrô đang tắt',
        cameraOn: 'Camera đang bật',
        cameraOff: 'Camera đang tắt',
        hasInput: 'Đang giữ chuột và bàn phím',
        giveInput: 'Giao chuột và bàn phím',
        takeInput: 'Lấy lại chuột và bàn phím',
        gamepad: 'Gamepad {number}',
    },
    roomFull: {
        title: 'Phòng đã đầy',
        message: 'Phòng này đã có số người tối đa cho phép.',
    },
};

// Thai
const th: Strings<typeof en> = {
    pageTitle: 'ความร่วมมือ SealSkin',
    localUsername: 'คุณ',
    settings: {
        title: 'การตั้งค่า',
        microphoneLabel: 'ไมโครโฟน',
        webcamLabel: 'เว็บแคม',
    },
    alerts: {
        errorTitle: 'ข้อผิดพลาด',
        dismiss: 'ตกลง',
        webcodecsUnsupported: 'เบราว์เซอร์ของคุณไม่รองรับ WebCodecs ซึ่งจำเป็นสำหรับฟีเจอร์นี้',
        mediaAccessError: 'ไม่สามารถเข้าถึงกล้องหรือไมโครโฟนของคุณได้: {message}',
    },
    devices: {
        unlabeledDevice: 'อุปกรณ์ {kind} {number}',
    },
    tooltips: {
        toggleBar: 'แสดงหรือซ่อนแถบ',
        toggleRemoteAudio: 'ปิด/เปิดเสียง',
        toggleRemoteVideo: 'ปิด/เปิดวิดีโอ',
        toggleLocalMic: 'ปิด/เปิดไมโครโฟน',
        toggleLocalWebcam: 'เริ่ม/หยุดเว็บแคม',
        toggleSessionAudio: 'ปิด/เปิดเสียงเซสชัน',
        sessionVolume: 'ระดับเสียงเซสชัน',
        reply: 'ตอบกลับ',
        cancelReply: 'ยกเลิกการตอบกลับ',
        designateSpeaker: 'กำหนดเป็นผู้พูด',
        stopApp: 'หยุด',
        restartApp: 'รีสตาร์ท',
        swapApp: 'สลับไปแอปนี้',
        cannotStopActive: 'ไม่สามารถหยุดแอปที่ใช้งานอยู่',
        reloadStream: 'โหลดสตรีมใหม่',
        gamingMode: 'โหมดเกม',
        lockResolution: 'ล็อก/ปลดล็อกความละเอียด',
        resizeClient: 'ปรับขนาดตามไคลเอนต์',
        invite: 'เชิญใครสักคนเข้าร่วมเซสชันนี้',
    },
    usernamePrompt: {
        title: 'ยินดีต้อนรับ!',
        description: 'โปรดเลือกชื่อผู้ใช้เพื่อเข้าร่วมเซสชัน',
        placeholder: 'ชื่อของคุณ',
        joinButton: 'เข้าร่วม',
    },
    chat: {
        send: 'ส่ง',
        inputPlaceholder: 'พิมพ์ข้อความ...',
        selfUsername: 'คุณ',
        replyingTo: 'กำลังตอบกลับ <b>{sender}</b>',
    },
    systemMessages: {
        userJoined: '<b>{username}</b> ได้เข้าร่วมห้องแล้ว',
        userLeft: '<b>{username}</b> ได้ออกจากห้องแล้ว',
        usernameChanged: '<b>{old_username}</b> ตอนนี้เป็นที่รู้จักในชื่อ <b>{new_username}</b>',
        swappedApp: 'สลับไปที่แอปพลิเคชัน: {app_name}',
        systemSender: 'ระบบ',
    },
    inviteLinks: {
        participant: 'ลิงก์เชิญผู้ร่วมงาน',
        readonly: 'ลิงก์เชิญผู้ชม',
        copied: 'คัดลอกลิงก์แล้ว',
        failed: 'ไม่สามารถคัดลอกลิงก์ได้',
    },
    disconnect: {
        title: 'ตัดการเชื่อมต่อแล้ว',
        message: 'เซสชันสิ้นสุดลงแล้ว',
    },
    waiting: {
        title: 'ผู้ควบคุมไม่อยู่',
        message: 'เซสชันกำลังทำงาน กำลังรอให้ผู้ควบคุมดำเนินการสตรีมต่อ',
    },
    startMenu: {
        launchTab: 'เปิดใหม่',
        activeTab: 'เซสชันที่ใช้งานอยู่',
        searchPlaceholder: 'ค้นหาแอป...',
        appsButton: 'แอป',
        appsTitle: 'แอปพลิเคชัน',
        loading: 'กำลังโหลด...',
        activeVisible: 'ใช้งานอยู่ (มองเห็น)',
        runningBackground: 'กำลังทำงาน (พื้นหลัง)',
    },
    people: {
        title: 'ผู้คน',
        controller: 'ผู้ควบคุม',
        you: '(คุณ)',
        away: 'ไม่อยู่',
        roles: {
            controller: 'ควบคุมเซสชัน',
            participant: 'ผู้ร่วมงาน',
            readonly: 'ผู้ชม',
        },
        micOn: 'ไมโครโฟนเปิดอยู่',
        micOff: 'ไมโครโฟนปิดอยู่',
        cameraOn: 'กล้องเปิดอยู่',
        cameraOff: 'กล้องปิดอยู่',
        hasInput: 'ถือเมาส์และคีย์บอร์ดอยู่',
        giveInput: 'ส่งต่อเมาส์และคีย์บอร์ด',
        takeInput: 'เอาเมาส์และคีย์บอร์ดคืน',
        gamepad: 'เกมแพด {number}',
    },
    roomFull: {
        title: 'ห้องเต็ม',
        message: 'ห้องนี้มีคนครบตามจำนวนที่อนุญาตแล้ว',
    },
};

// Filipino
const fil: Strings<typeof en> = {
    pageTitle: 'Pakikipagtulungan sa SealSkin',
    localUsername: 'Ikaw',
    settings: {
        title: 'Mga Setting',
        microphoneLabel: 'Mikropono',
        webcamLabel: 'Webcam',
    },
    alerts: {
        errorTitle: 'Error',
        dismiss: 'OK',
        webcodecsUnsupported: 'Hindi sinusuportahan ng iyong browser ang WebCodecs, na kinakailangan para sa feature na ito.',
        mediaAccessError: 'Hindi ma-access ang iyong camera o mikropono: {message}',
    },
    devices: {
        unlabeledDevice: '{kind} device {number}',
    },
    tooltips: {
        toggleBar: 'Ipakita o itago ang bar',
        toggleRemoteAudio: 'I-mute/I-unmute ang Audio',
        toggleRemoteVideo: 'I-mute/I-unmute ang Video',
        toggleLocalMic: 'I-mute/I-unmute ang Mikropono',
        toggleLocalWebcam: 'Simulan/Itigil ang Webcam',
        toggleSessionAudio: 'I-mute/I-unmute ang Audio ng Session',
        sessionVolume: 'Volume ng Session',
        reply: 'Sumagot',
        cancelReply: 'Kanselahin ang Sagot',
        designateSpeaker: 'Italaga bilang Tagapagsalita',
        stopApp: 'Itigil',
        restartApp: 'I-restart',
        swapApp: 'Lumipat sa app na ito',
        cannotStopActive: 'Hindi mapatigil ang aktibong app',
        reloadStream: 'I-reload ang Stream',
        gamingMode: 'Gaming Mode',
        lockResolution: 'I-lock/I-unlock ang Resolusyon',
        resizeClient: 'I-resize sa Client',
        invite: 'Mag-imbita ng isang tao sa session na ito',
    },
    usernamePrompt: {
        title: 'Maligayang pagdating!',
        description: 'Mangyaring pumili ng username para sumali sa session.',
        placeholder: 'Iyong Pangalan',
        joinButton: 'Sumali',
    },
    chat: {
        send: 'Ipadala',
        inputPlaceholder: 'Mag-type ng mensahe...',
        selfUsername: 'Ikaw',
        replyingTo: 'Sumasagot kay <b>{sender}</b>',
    },
    systemMessages: {
        userJoined: 'Si <b>{username}</b> ay sumali sa room.',
        userLeft: 'Si <b>{username}</b> ay umalis sa room.',
        usernameChanged: 'Si <b>{old_username}</b> ay kilala na ngayon bilang <b>{new_username}</b>.',
        swappedApp: 'Lumipat sa aplikasyon: {app_name}',
        systemSender: 'Sistema',
    },
    inviteLinks: {
        participant: 'Link ng Imbitasyon para sa Katuwang',
        readonly: 'Link ng Imbitasyon para sa Manonood',
        copied: 'Nakopya ang link',
        failed: 'Hindi makopya ang link',
    },
    disconnect: {
        title: 'Nadiskonekta',
        message: 'Nagtapos na ang session.',
    },
    waiting: {
        title: 'Wala ang Controller',
        message: 'Aktibo ang session. Hinihintay ang controller na ipagpatuloy ang stream.',
    },
    startMenu: {
        launchTab: 'Ilunsad ang Bago',
        activeTab: 'Mga Aktibong Session',
        searchPlaceholder: 'Maghanap ng mga app...',
        appsButton: 'APPS',
        appsTitle: 'Mga Aplikasyon',
        loading: 'Naglo-load...',
        activeVisible: 'Aktibo (Nakikita)',
        runningBackground: 'Tumatakbo (Background)',
    },
    people: {
        title: 'Mga Tao',
        controller: 'Controller',
        you: '(ikaw)',
        away: 'Wala',
        roles: {
            controller: 'Nagpapatakbo ng session',
            participant: 'Katuwang',
            readonly: 'Manonood',
        },
        micOn: 'Naka-on ang mikropono',
        micOff: 'Naka-off ang mikropono',
        cameraOn: 'Naka-on ang camera',
        cameraOff: 'Naka-off ang camera',
        hasInput: 'Hawak ang mouse at keyboard',
        giveInput: 'Ibigay ang mouse at keyboard',
        takeInput: 'Bawiin ang mouse at keyboard',
        gamepad: 'Gamepad {number}',
    },
    roomFull: {
        title: 'Puno ang Room',
        message: 'Nasa pinakamaraming taong pinapayagan na ang room na ito.',
    },
};

// Danish
const da: Strings<typeof en> = {
    pageTitle: 'SealSkin Samarbejde',
    localUsername: 'Dig',
    settings: {
        title: 'Indstillinger',
        microphoneLabel: 'Mikrofon',
        webcamLabel: 'Webcam',
    },
    alerts: {
        errorTitle: 'Fejl',
        dismiss: 'OK',
        webcodecsUnsupported: 'Din browser understøtter ikke WebCodecs, hvilket er påkrævet for denne funktion.',
        mediaAccessError: 'Kunne ikke få adgang til dit kamera eller din mikrofon: {message}',
    },
    devices: {
        unlabeledDevice: '{kind}-enhed {number}',
    },
    tooltips: {
        toggleBar: 'Vis eller skjul bjælken',
        toggleRemoteAudio: 'Slå lyd til/fra',
        toggleRemoteVideo: 'Slå video til/fra',
        toggleLocalMic: 'Slå mikrofon til/fra',
        toggleLocalWebcam: 'Start/Stop webcam',
        toggleSessionAudio: 'Slå sessionslyd til/fra',
        sessionVolume: 'Sessionslydstyrke',
        reply: 'Svar',
        cancelReply: 'Annuller svar',
        designateSpeaker: 'Udpeg som taler',
        stopApp: 'Stop',
        restartApp: 'Genstart',
        swapApp: 'Skift til denne app',
        cannotStopActive: 'Kan ikke stoppe aktiv app',
        reloadStream: 'Genindlæs stream',
        gamingMode: 'Spiltilstand',
        lockResolution: 'Lås/Lås op for opløsning',
        resizeClient: 'Tilpas størrelse til klient',
        invite: 'Inviter nogen til denne session',
    },
    usernamePrompt: {
        title: 'Velkommen!',
        description: 'Vælg venligst et brugernavn for at deltage i sessionen.',
        placeholder: 'Dit navn',
        joinButton: 'Deltag',
    },
    chat: {
        send: 'Send',
        inputPlaceholder: 'Skriv en besked...',
        selfUsername: 'Dig',
        replyingTo: 'Svarer til <b>{sender}</b>',
    },
    systemMessages: {
        userJoined: '<b>{username}</b> er kommet ind i rummet.',
        userLeft: '<b>{username}</b> har forladt rummet.',
        usernameChanged: '<b>{old_username}</b> er nu kendt som <b>{new_username}</b>.',
        swappedApp: 'Skiftede til applikation: {app_name}',
        systemSender: 'System',
    },
    inviteLinks: {
        participant: 'Invitationslink til samarbejdspartner',
        readonly: 'Invitationslink til tilskuer',
        copied: 'Link kopieret',
        failed: 'Kunne ikke kopiere linket',
    },
    disconnect: {
        title: 'Forbindelse afbrudt',
        message: 'Sessionen er afsluttet.',
    },
    waiting: {
        title: 'Controlleren er væk',
        message: 'Sessionen er aktiv. Venter på at controlleren genoptager streamen.',
    },
    startMenu: {
        launchTab: 'Start ny',
        activeTab: 'Aktive sessioner',
        searchPlaceholder: 'Søg apps...',
        appsButton: 'APPS',
        appsTitle: 'Applikationer',
        loading: 'Indlæser...',
        activeVisible: 'Aktiv (Synlig)',
        runningBackground: 'Kører (Baggrund)',
    },
    people: {
        title: 'Personer',
        controller: 'Controller',
        you: '(dig)',
        away: 'Væk',
        roles: {
            controller: 'Styrer sessionen',
            participant: 'Samarbejdspartner',
            readonly: 'Tilskuer',
        },
        micOn: 'Mikrofon til',
        micOff: 'Mikrofon fra',
        cameraOn: 'Kamera til',
        cameraOff: 'Kamera fra',
        hasInput: 'Har mus og tastatur',
        giveInput: 'Giv mus og tastatur',
        takeInput: 'Tag mus og tastatur tilbage',
        gamepad: 'Gamepad {number}',
    },
    roomFull: {
        title: 'Rummet er fuldt',
        message: 'Dette rum har allerede så mange personer, som det tillader.',
    },
};


const translations: Record<string, Strings<typeof en>> = {
    en,
    es,
    zh,
    hi,
    pt,
    fr,
    ru,
    de,
    tr,
    it,
    nl,
    ar,
    ko,
    ja,
    vi,
    th,
    fil,
    da,
};

/**
 * The value at a dotted key of a dictionary.
 * @param dict The dictionary.
 * @param keys The key's parts.
 * @returns The string or block there, or undefined where there is none.
 */
function lookup(dict: unknown, keys: string[]): unknown {
    return keys.reduce<unknown>((obj, k) => (isRecord(obj) && obj[k] !== undefined) ? obj[k] : undefined, dict);
}

/**
 * The room's strings in a language.
 * @param langCode A BCP 47 tag; its language picks the dictionary, English where there is none.
 * @returns `t`, the string at a dotted key with its `{name}` placeholders and `{name, plural, ...}` choices
 *     filled from `variables`, in English where the language lacks it, or the key itself where neither
 *     has a string; and `lang`, the dictionary's language.
 */
export function getTranslator(langCode = 'en'): { t: Translator; lang: string } {
    const baseLang = localeOf(langCode)?.language ?? 'en';
    const lang = Object.hasOwn(translations, baseLang) ? baseLang : 'en';
    const langDict = translations[lang];
    const fallbackDict = translations.en;

    const apart = isRightToLeft(lang) ? isolated : (value: string) => value;

    const t: Translator = (key, variables = {}) => {
        const keys = key.split('.');
        let value = lookup(langDict, keys);

        if (value === undefined) {
            value = lookup(fallbackDict, keys);
        }

        if (typeof value !== 'string') {
            console.warn(`Translation key not found: ${key}`);
            return key;
        }

        let processedText = value.replace(/\{(\w+),\s*plural,((?:[^{}]|\{(?:[^{}]|\{[^{}]*\})*\})*)\}/g, (match: string, varName: string, rulesStr: string) => {
            if (!Object.hasOwn(variables, varName)) return match;
            const count = variables[varName];
            const rules: Record<string, string> = {};
            const ruleRegex = /\b(\w+)\s*\{((?:[^{}]|{[^{}]*})*)\}/g;
            let ruleMatch;
            while ((ruleMatch = ruleRegex.exec(rulesStr)) !== null) {
                rules[ruleMatch[1]] = ruleMatch[2];
            }
            let resultText;
            if (count === 1 && rules.one) resultText = rules.one;
            else if (rules.other) resultText = rules.other;
            else return match;
            return resultText;
        });

        for (const placeholder in variables) {
            const regex = new RegExp(`\\{${placeholder}\\}`, 'g');
            const substitution = apart(String(variables[placeholder]));
            processedText = processedText.replace(regex, () => substitution);
        }

        return processedText;
    };

    return { t, lang };
}
