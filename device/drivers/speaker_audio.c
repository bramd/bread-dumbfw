// SPDX-License-Identifier: GPL-2.0-only
/* Original recovery machine adapter using upstream SSC and codec drivers.
 * Board wiring comes from local DTBs; no vendor machine driver is included.
 */
#include <linux/clk.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <sound/pcm_params.h>
#include <sound/soc.h>
#include "../../../sound/soc/codecs/da7213.h"
#include "../../../sound/soc/codecs/rt5640.h"

struct bread_audio {
	struct snd_soc_card card;
	struct snd_soc_dai_link link;
	struct snd_soc_dai_link_component cpu, codec, platform;
	struct clk *mclk;
	bool rt5640;
};

static const struct snd_soc_dapm_widget bread_audio_widgets[] = {
	SND_SOC_DAPM_SPK("Speaker", NULL),
};

static const struct snd_soc_dapm_route da7213_routes[] = {
	{ "Speaker", NULL, "LINE" },
};

static const struct snd_soc_dapm_route rt5640_routes[] = {
	{ "Speaker", NULL, "SPOLP" },
	{ "Speaker", NULL, "SPOLN" },
	{ "Speaker", NULL, "SPORP" },
	{ "Speaker", NULL, "SPORN" },
};

static int bread_audio_startup(struct snd_pcm_substream *substream)
{
	int ret;

	ret = snd_pcm_hw_constraint_single(substream->runtime,
					 SNDRV_PCM_HW_PARAM_CHANNELS, 2);
	if (ret)
		return ret;
	ret = snd_pcm_hw_constraint_mask64(substream->runtime,
				 SNDRV_PCM_HW_PARAM_FORMAT, SNDRV_PCM_FMTBIT_S16_LE);
	if (ret)
		return ret;
	return snd_pcm_hw_constraint_single(substream->runtime,
					   SNDRV_PCM_HW_PARAM_RATE, 48000);
}

static int bread_audio_hw_params(struct snd_pcm_substream *substream,
				struct snd_pcm_hw_params *params)
{
	struct snd_soc_pcm_runtime *rtd = snd_soc_substream_to_rtd(substream);
	struct bread_audio *audio = snd_soc_card_get_drvdata(rtd->card);
	struct snd_soc_dai *codec = snd_soc_rtd_to_codec(rtd, 0);
	unsigned int rate = params_rate(params);
	int ret;

	if (rate != 48000 || params_channels(params) != 2 ||
	    params_format(params) != SNDRV_PCM_FORMAT_S16_LE)
		return -EINVAL;

	/* The DA7213 gives the clocks: as consumer it waits 400 ms for the SSC's, which only
	 * start after that. The RT5640 multiplies the SSC's BCLK by 8, as the SSC rounds
	 * its divider: 48 kHz can differ slightly on the wire.
	 */
	if (!audio->rt5640)
		return snd_soc_dai_set_sysclk(codec, DA7213_CLKSRC_MCLK,
					     clk_get_rate(audio->mclk), SND_SOC_CLOCK_IN);

	ret = snd_soc_dai_set_pll(codec, 0, RT5640_PLL1_S_BCLK1,
				 rate * 32, rate * 256);
	if (ret)
		return ret;
	return snd_soc_dai_set_sysclk(codec, RT5640_SCLK_S_PLL1,
				     rate * 256, SND_SOC_CLOCK_IN);
}

static const struct snd_soc_ops bread_audio_ops = {
	.startup = bread_audio_startup,
	.hw_params = bread_audio_hw_params,
};

static void bread_audio_put_node(void *node)
{
	of_node_put(node);
}

static int bread_audio_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct bread_audio *audio;
	int ret;

	audio = devm_kzalloc(dev, sizeof(*audio), GFP_KERNEL);
	if (!audio)
		return -ENOMEM;
	audio->rt5640 = of_device_is_compatible(dev->of_node,
					      "braille-unlocker,rt5640-speaker");
	audio->cpu.of_node = of_parse_phandle(dev->of_node, "audio-cpu", 0);
	if (!audio->cpu.of_node)
		return -EINVAL;
	ret = devm_add_action_or_reset(dev, bread_audio_put_node, audio->cpu.of_node);
	if (ret)
		return ret;
	audio->codec.of_node = of_parse_phandle(dev->of_node, "audio-codec", 0);
	if (!audio->codec.of_node)
		return -EINVAL;
	ret = devm_add_action_or_reset(dev, bread_audio_put_node, audio->codec.of_node);
	if (ret)
		return ret;
	if (!audio->rt5640) {
		audio->mclk = devm_get_clk_from_child(dev, audio->codec.of_node, "mclk");
		if (IS_ERR(audio->mclk))
			return dev_err_probe(dev, PTR_ERR(audio->mclk), "codec mclk unavailable\n");
	}
	audio->codec.dai_name = audio->rt5640 ? "rt5640-aif1" : "da7213-hifi";
	audio->platform.of_node = audio->cpu.of_node;
	audio->link.name = "Recovery speaker";
	audio->link.stream_name = "Recovery playback";
	audio->link.cpus = &audio->cpu;
	audio->link.num_cpus = 1;
	audio->link.codecs = &audio->codec;
	audio->link.num_codecs = 1;
	audio->link.platforms = &audio->platform;
	audio->link.num_platforms = 1;
	audio->link.dai_fmt = SND_SOC_DAIFMT_I2S | SND_SOC_DAIFMT_NB_NF |
			      (audio->rt5640 ? SND_SOC_DAIFMT_CBC_CFC : SND_SOC_DAIFMT_CBP_CFP);
	audio->link.playback_only = 1;
	audio->link.ops = &bread_audio_ops;
	audio->card.dev = dev;
	audio->card.owner = THIS_MODULE;
	audio->card.name = audio->rt5640 ? "recovery-rt5640" : "recovery-da7213";
	audio->card.dai_link = &audio->link;
	audio->card.num_links = 1;
	audio->card.dapm_widgets = bread_audio_widgets;
	audio->card.num_dapm_widgets = ARRAY_SIZE(bread_audio_widgets);
	audio->card.dapm_routes = audio->rt5640 ? rt5640_routes : da7213_routes;
	audio->card.num_dapm_routes = audio->rt5640 ? ARRAY_SIZE(rt5640_routes) :
						   ARRAY_SIZE(da7213_routes);
	snd_soc_card_set_drvdata(&audio->card, audio);
	return devm_snd_soc_register_card(dev, &audio->card);
}

static const struct of_device_id bread_audio_of_match[] = {
	{ .compatible = "braille-unlocker,da7213-speaker" },
	{ .compatible = "braille-unlocker,rt5640-speaker" },
	{ }
};
MODULE_DEVICE_TABLE(of, bread_audio_of_match);

static struct platform_driver bread_audio_driver = {
	.probe = bread_audio_probe,
	.driver = {
		.name = "bread-recovery-audio",
		.of_match_table = bread_audio_of_match,
	},
};
module_platform_driver(bread_audio_driver);
MODULE_LICENSE("GPL");
